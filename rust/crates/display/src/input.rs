use crate::{Layout, Page};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Focus(usize),
    Activate(usize),
    Favorite(usize),
    Adjust(usize, i8),
    Tab(usize),
    Confirm,
    Back,
    /// Unconsumed libnx buttons, e.g. X, Y or Plus.
    Buttons(u64),
}

impl Page {
    fn focus(&mut self, i: usize) -> Option<Action> {
        let i = i.min(self.rows.len().checked_sub(1)?);
        self.selected = i;
        Some(Action::Focus(i))
    }
    /// Takes padGetButtonsDown bits. Focus moves locally. The caller applies all
    /// other actions, including tab changes, against its current data model.
    pub fn buttons(&mut self, down: u64) -> Option<Action> {
        if down == 0 {
            return None;
        }
        if down & 2 != 0 {
            return Some(Action::Back);
        }
        if self.confirmation.is_some() {
            return (down & 1 != 0).then_some(Action::Confirm);
        }
        if self.tabs_visible() && down & 0xc0 != 0 {
            let n = self.tabs.len();
            let step = if down & 0x40 != 0 { n - 1 } else { 1 };
            return Some(Action::Tab((self.current_tab() + step) % n));
        }
        let Some(i) = self.selected() else {
            return Some(Action::Buttons(down));
        };
        let cols = self.columns();
        // D-pad and both sticks use the same nibble in consecutive groups.
        let dir = (down >> 12 | down >> 16 | down >> 20) & 15;
        if dir & 2 != 0 {
            return self.focus(i.saturating_sub(cols));
        }
        if dir & 8 != 0 {
            return self.focus(i + cols);
        }
        if dir & 5 != 0 {
            let left = dir & 1 != 0;
            if cols > 1 {
                return self.focus(if left { i.saturating_sub(1) } else { i + 1 });
            }
            return (!self.rows[i].disabled)
                .then_some(Action::Adjust(i, if left { -1 } else { 1 }));
        }
        if down & 1 != 0 {
            return (!self.rows[i].disabled).then_some(Action::Activate(i));
        }
        if self.layout == Layout::Grid && down & 4 != 0 {
            return (!self.rows[i].disabled && !self.rows[i].hide_star)
                .then_some(Action::Favorite(i));
        }
        Some(Action::Buttons(down))
    }
}

#[derive(Default)]
pub struct Touch {
    start: Option<(usize, usize, Option<Action>, bool)>,
    last: (usize, usize),
    moved: bool,
}

impl Touch {
    /// One sample per poll. Supply None on release. Reset on page replacement.
    pub fn sample(&mut self, page: &mut Page, point: Option<(usize, usize)>) -> Option<Action> {
        if let Some((x, y)) = point {
            self.last = (x, y);
            if let Some((sx, sy, ..)) = self.start {
                self.moved |= sx.abs_diff(x) > 16 || sy.abs_diff(y) > 16;
            } else {
                self.start = Some((x, y, page.hit_test(x, y), page.confirmation.is_some()));
                self.moved = false;
            }
            return None;
        }
        let (sx, sy, target, dialog) = self.start.take()?;
        let (x, y) = self.last;
        if dialog != page.confirmation.is_some() {
            return None;
        }
        if self.moved {
            if dialog || sy.abs_diff(y) < 48 || sx.abs_diff(x) > sy.abs_diff(y) {
                return None;
            }
            if matches!(target, Some(Action::Tab(_))) {
                return page.buttons(if y < sy { 0x80 } else { 0x40 });
            }
            if !page.boxes().any(|(_, r)| r.contains(sx, sy)) {
                return None;
            }
            let cols = page.columns();
            let i = page.selected()?;
            let lines = page.visible_lines();
            let top = page.first_line();
            let delta = (sy.abs_diff(y) / if cols == 1 { 75 } else { 264 }).max(1);
            let line = if y < sy {
                top + lines - 1 + delta
            } else {
                (top + lines - 1).saturating_sub(delta)
            };
            return page.focus(line * cols + i % cols);
        }
        if page.hit_test(x, y) != target {
            return None;
        }
        if let Some(Action::Activate(i) | Action::Favorite(i)) = target {
            page.selected = i
        }
        target
    }
}
