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
/// Rows visible at once in a list or overlay.
pub const LIST_SLOTS: usize = 7;
pub const LIST_PITCH: usize = 75;
pub(crate) const SIDEBAR_WIDTH: usize = 410;
pub(crate) const PANEL: Rect = Rect(36, 34, 510, 652);
pub(crate) const THIRD_ANSWER: Rect = Rect(330, 323, 620, 68);
pub(crate) const CANCEL: Rect = Rect(330, 409, 298, 68);
pub(crate) const ACCEPT: Rect = Rect(652, 409, 298, 68);
pub(crate) const QR: Rect = Rect(860, 184, 368, 368);
pub(crate) const BACK: Rect = Rect(36, 646, 145, 74);

impl crate::Pairing {
    pub(crate) fn bounds(&self) -> (Rect, Rect) {
        let height = if self.pin.is_empty() { 232 } else { 368 };
        let top = (720 - height) / 2;
        (
            Rect(296, top, 688, height),
            Rect(296, top + height - 76, 688, 76),
        )
    }
}

// Match AppLibraryPaging.hpp and favorite_tab.cpp. Keep the model's flat
// indices: headers and empty cells are never focus or artwork targets.
const COLUMNS: usize = 5;
pub(crate) const TILE_HEIGHT: usize = 224;
#[cfg(feature = "box-art")]
pub(crate) const TILE_WIDTH: usize = (1232 - (SIDEBAR_WIDTH + 24) + 16) / COLUMNS - 16;
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Line {
    Bar,
    Apps,
    Host,
    Continuation,
}

impl Page {
    /// Row zero is the profile action. A pagination action follows the apps.
    pub fn applications(&mut self, more: bool) {
        self.layout = Layout::Grid;
        self.library.clear();
        let Some(profile) = self.rows.first_mut() else {
            return;
        };
        profile.hide_star = true;
        self.library.push((0, Line::Bar));
        let end = self.rows.len() - usize::from(more);
        self.library
            .extend((1..end).step_by(COLUMNS).map(|i| (i, Line::Apps)));
        if more && end > 0 {
            self.rows[end].hide_star = true;
            self.library.push((end, Line::Bar));
        }
    }

    /// Each nonempty host gets a new grid even when two hosts have the same name.
    pub fn favorites(&mut self, counts: impl IntoIterator<Item = usize>) {
        self.layout = Layout::Grid;
        self.library.clear();
        let mut start: usize = 0;
        for count in counts {
            let end = self.rows.len().min(start.saturating_add(count));
            for i in (start..end).step_by(COLUMNS) {
                self.library.push((
                    i,
                    if i == start {
                        Line::Host
                    } else {
                        Line::Continuation
                    },
                ));
            }
            start = end;
        }
        if start != self.rows.len() {
            self.library.clear();
        }
    }

    pub(crate) fn line(&self, i: usize) -> usize {
        if self.library.is_empty() {
            return i / self.columns();
        }
        self.library
            .partition_point(|(start, _)| *start <= i)
            .saturating_sub(1)
    }

    pub(crate) fn start(&self, line: usize) -> usize {
        if self.library.is_empty() {
            return self.rows.len().min(line * self.columns());
        }
        self.library
            .get(line)
            .map_or(self.rows.len(), |&(i, _)| i.min(self.rows.len()))
    }

    pub(crate) fn total_lines(&self) -> usize {
        self.library
            .len()
            .max(self.rows.len().div_ceil(self.columns()))
    }

    pub(crate) fn vertical(&self, i: usize, target: usize) -> usize {
        let column = i - self.start(self.line(i));
        let last = self.start(target + 1).saturating_sub(1);
        (self.start(target) + column).min(last)
    }

    pub(crate) fn columns(&self) -> usize {
        if !self.library.is_empty() {
            COLUMNS
        } else if self.layout == Layout::Grid {
            4
        } else {
            1
        }
    }
    pub(crate) fn visible_lines(&self) -> usize {
        if self.layout == Layout::Grid && self.bottom_line() > self.min_bottom() {
            2
        } else {
            self.min_bottom() + 1
        }
    }
    pub fn bottom_line(&self) -> usize {
        self.content_scroll()
            .map_or_else(|| self.resting_line(), |p| p.bottom)
    }
    /// The bottom line once no finger is moving the list.
    pub(crate) fn resting_line(&self) -> usize {
        if let Some(bottom) = self.list_bottom.filter(|&i| i < self.rows.len()) {
            return bottom;
        }
        let line = self.line(self.selected().unwrap_or(0));
        let Some(window) = self.window.filter(|_| self.layout == Layout::Overlay) else {
            return line;
        };
        let rows = self.min_bottom() + 1;
        let window = window.min(self.total_lines().saturating_sub(1));
        if line > window {
            line
        } else if line + rows <= window {
            (line + rows - 1).max(self.min_bottom())
        } else {
            window.max(self.min_bottom())
        }
    }
    pub(crate) fn first_line(&self) -> usize {
        self.bottom_line().saturating_sub(self.visible_lines() - 1)
    }
    pub(crate) fn tabs_visible(&self) -> bool {
        self.layout != Layout::Overlay && !self.tabs.is_empty()
    }
    pub(crate) fn current_tab(&self) -> usize {
        self.tab.min(self.tabs.len().saturating_sub(1))
    }
    pub(crate) fn focused_tab(&self) -> Option<usize> {
        self.tab_focus
            .filter(|&i| self.tabs_visible() && i < self.tabs.len())
    }
    pub(crate) const TAB_SPACING: usize = 70;
    pub(crate) fn resting_tab_bottom(&self) -> usize {
        self.tab_bottom
            .filter(|&i| i < self.tabs.len())
            .or_else(|| self.focused_tab())
            .unwrap_or_else(|| self.current_tab())
            .max(6)
    }

    /// Keep a visible tab in place. Move the seven-row window only at its edges.
    pub fn tab_bottom_for(bottom: usize, index: usize) -> usize {
        bottom.max(6).clamp(index, index.saturating_add(6))
    }

    /// Move a swiped sidebar only as far as necessary for controller navigation.
    pub fn reveal_tab(&self, index: usize) -> Option<usize> {
        self.tab_bottom
            .map(|_| Self::tab_bottom_for(self.resting_tab_bottom(), index))
    }

    pub(crate) fn tab_boxes(&self) -> impl Iterator<Item = (usize, Rect)> {
        let first = self
            .tab_scroll()
            .map(|p| p.bottom)
            .unwrap_or_else(|| self.resting_tab_bottom())
            .saturating_sub(6);
        let count = if self.tabs_visible() {
            self.tabs.len()
        } else {
            0
        };
        let extra = usize::from(self.tab_scroll().is_some_and(|p| p.offset > 0));
        (first..count).take(7 + extra).enumerate().map(|(n, i)| {
            (
                i,
                Rect(
                    80,
                    122 + n * Self::TAB_SPACING,
                    SIDEBAR_WIDTH - 120,
                    Self::TAB_SPACING,
                ),
            )
        })
    }
    /// Where in-stream rows start and how far apart they are. A note takes a
    /// little from each row, so it does not cost a visible one.
    pub(crate) fn overlay_rows(&self) -> (usize, usize) {
        if self.note.is_empty() {
            (116, 71)
        } else {
            (136, 68)
        }
    }
    /// Tabs across the top of the in-stream panel.
    pub(crate) fn overlay_tabs(&self) -> impl Iterator<Item = (usize, Rect)> + '_ {
        let tabs = if self.layout == Layout::Overlay {
            &self.tabs[..]
        } else {
            &[]
        };
        // Share the width by label length, so long names stay readable.
        let weight = |label: &String| label.chars().count() + 4;
        let total: usize = tabs.iter().map(weight).sum();
        let mut before = 0;
        tabs.iter().enumerate().map(move |(i, label)| {
            let x = 54 + 474 * before / total;
            before += weight(label);
            (i, Rect(x, 52, 54 + 474 * before / total - x, 52))
        })
    }
    /// Indices of rows rendered in the current viewport.
    pub fn visible_rows(&self) -> std::ops::Range<usize> {
        let first = self.first_line();
        let extra = usize::from(self.content_scroll().is_some_and(|p| p.offset > 0));
        self.start(first)..self.start(first + self.visible_lines() + extra)
    }
    pub(crate) fn boxes(&self) -> impl Iterator<Item = (usize, Rect)> + '_ {
        let cols = self.columns();
        let left = if self.tabs_visible() {
            SIDEBAR_WIDTH + 24
        } else {
            48
        };
        let right = if self.layout == Layout::List && self.qr.is_some() {
            834
        } else {
            1232
        };
        let step = (right - left + 16) / cols;
        let first = self.first_line();
        let mut top = 100;
        self.visible_rows().enumerate().map(move |(n, i)| {
            if !self.library.is_empty() {
                let line = self.line(i);
                let (start, kind) = self.library[line];
                let col = i - start;
                if col == 0 && (kind == Line::Host || (line == first && kind == Line::Continuation))
                {
                    top += 36;
                }
                let rect = if kind == Line::Bar {
                    Rect(left, top, right - left, 54)
                } else {
                    Rect(left + col * step, top, step - 16, TILE_HEIGHT)
                };
                if i + 1 == self.start(line + 1) {
                    top += rect.3 + 10;
                }
                return (i, rect);
            }
            let rect = match self.layout {
                Layout::Grid => Rect(left + n % cols * step, 110 + n / cols * 264, step - 16, 248),
                Layout::List => Rect(left, 110 + n * LIST_PITCH, right - left, 69),
                Layout::Overlay => {
                    let (top, pitch) = self.overlay_rows();
                    Rect(
                        54,
                        top + n * pitch,
                        474,
                        pitch - if pitch == 71 { 6 } else { 5 },
                    )
                }
            };
            (i, rect)
        })
    }

    /// Buttons that share a row, evenly spaced across it.
    pub(crate) fn button_boxes(r: Rect, count: usize) -> impl Iterator<Item = Rect> {
        const GAP: usize = 8;
        let width = (r.2 + GAP) / count.max(1) - GAP;
        (0..count).map(move |i| Rect(r.0 + i * (width + GAP), r.1 + 3, width, r.3 - 6))
    }

    pub(crate) fn is_slider(&self, i: usize) -> bool {
        let row = &self.rows[i];
        self.slider_touch
            && matches!(self.layout, Layout::List | Layout::Overlay)
            && row.percent.is_some()
            && !row.disabled
    }

    pub fn hit_test(&self, x: usize, y: usize) -> Option<Action> {
        // A contact on a moving viewport brakes the scroll, never activates it.
        if self.scroll.is_some() {
            return None;
        }
        if let Some(link) = &self.link {
            return link.hit(x, y);
        }
        if let Some(pairing) = &self.pairing {
            let (_, cancel) = pairing.bounds();
            return cancel.contains(x, y).then_some(Action::Back);
        }
        if self.confirmation.is_some() {
            return if self.save_touch && THIRD_ANSWER.contains(x, y) {
                Some(Action::Buttons(1 << 11))
            } else if CANCEL.contains(x, y) {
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
        if self.end_session_touch && Rect(1080, BACK.1, 160, BACK.3).contains(x, y) {
            return Some(Action::Buttons(1 << 11));
        }
        if self.save_touch && Rect(1100, BACK.1, 144, BACK.3).contains(x, y) {
            return Some(Action::Buttons(1 << 10));
        }
        for (i, r) in self.tab_boxes().chain(self.overlay_tabs()) {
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
                let buttons = self.rows[i].buttons.len();
                if buttons > 0 {
                    return Self::button_boxes(r, buttons)
                        .position(|b| b.contains(x, y))
                        .map(|button| Action::RowButton(i, button));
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
