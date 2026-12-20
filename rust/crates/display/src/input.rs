use crate::{Layout, Page};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Focus(usize),
    Activate(usize),
    Favorite(usize),
    Adjust(usize, i8),
    /// Absolute position in thousandths, so 500 kbps bitrate steps remain reachable.
    Slide(usize, u16),
    Tab(usize),
    /// Reveal this sidebar destination without selecting it.
    FocusTab(usize),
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
        if self.pairing.is_some() {
            return None;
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
        if !self.library.is_empty() && dir != 0 {
            let line = self.line(i);
            let next = if dir & 2 != 0 {
                self.vertical(i, line.saturating_sub(1))
            } else if dir & 8 != 0 {
                self.vertical(i, (line + 1).min(self.total_lines() - 1))
            } else if dir & 1 != 0 {
                i.saturating_sub(1).max(self.start(line))
            } else {
                (i + 1).min(self.start(line + 1) - 1)
            };
            return self.focus(next);
        }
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
enum Motion {
    #[default]
    Still,
    Swipe,
    Sliding(u16),
    Cancelled,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TouchMode {
    Page,
    Confirmation,
    Pin,
    Verifying,
}

impl Page {
    fn touch_mode(&self) -> TouchMode {
        match &self.pairing {
            Some(pairing) if pairing.pin.is_empty() => TouchMode::Verifying,
            Some(_) => TouchMode::Pin,
            None if self.confirmation.is_some() => TouchMode::Confirmation,
            None => TouchMode::Page,
        }
    }
}

#[derive(Default)]
pub struct Touch {
    start: Option<(usize, usize, Option<Action>, TouchMode)>,
    last: (usize, usize),
    motion: Motion,
}

impl Touch {
    /// One sample per poll. Supply None on release. Reset on page replacement.
    pub fn sample(&mut self, page: &mut Page, point: Option<(usize, usize)>) -> Option<Action> {
        let mode = page.touch_mode();
        // Latch cancellation until lift, even if the original page returns.
        if self.start.is_some_and(|(_, _, _, start)| start != mode) {
            self.motion = Motion::Cancelled;
        }
        if let Some((x, y)) = point {
            self.last = (x, y);
            let Some((sx, sy, target, _)) = self.start else {
                self.start = Some((x, y, page.hit_test(x, y), mode));
                self.motion = Motion::Still;
                return None;
            };
            let (dx, dy) = (sx.abs_diff(x), sy.abs_diff(y));
            match self.motion {
                Motion::Still if dx.max(dy) <= 16 => return None,
                Motion::Still if dy >= dx || !matches!(target, Some(Action::Slide(..))) => {
                    self.motion = Motion::Swipe;
                    return None;
                }
                Motion::Swipe | Motion::Cancelled => return None,
                Motion::Still | Motion::Sliding(_) => {}
            }
            // Once the drag starts, keep its original row even when the finger
            // crosses another control or leaves the visible track.
            let Some(Action::Slide(i, _)) = target else {
                return None;
            };
            if page.hit_test(sx, sy) != target {
                self.motion = Motion::Cancelled;
                return None;
            }
            let (_, row) = page.boxes().find(|(index, _)| *index == i)?;
            let value = row.track(page.rows[i].art.is_some()).progress(x);
            if matches!(self.motion, Motion::Sliding(previous) if previous == value) {
                return None;
            }
            self.motion = Motion::Sliding(value);
            return Some(Action::Slide(i, value));
        }
        let (sx, sy, target, _) = self.start.take()?;
        let (x, y) = self.last;
        if matches!(self.motion, Motion::Sliding(_) | Motion::Cancelled) {
            return None;
        }
        if matches!(self.motion, Motion::Swipe) {
            if mode != TouchMode::Page || sy.abs_diff(y) < 48 || sx.abs_diff(x) > sy.abs_diff(y) {
                return None;
            }
            if matches!(target, Some(Action::Tab(_))) {
                if !page.focus_tab_swipes {
                    return page.buttons(if y < sy { 0x80 } else { 0x40 });
                }
                // The viewport ends at the focused tab. Scroll from the last
                // visible item even when the selected host is at the top.
                let (last, _) = page.tab_boxes().last()?;
                let (first, _) = page.tab_boxes().next()?;
                let lines = (sy.abs_diff(y) / Page::TAB_SPACING).max(1);
                let next = if y < sy {
                    last.saturating_add(lines).min(page.tabs.len() - 1)
                } else {
                    last - lines.min(first)
                };
                return (next != last).then_some(Action::FocusTab(next));
            }
            if !page.boxes().any(|(_, r)| r.contains(sx, sy)) {
                return None;
            }
            let cols = page.columns();
            let i = page.selected()?;
            let lines = page.visible_lines();
            let top = page.first_line();
            // Overscroll must not change what the next A press activates.
            if (y > sy && top == 0) || (y < sy && top + lines >= page.total_lines()) {
                return None;
            }
            let delta = (sy.abs_diff(y) / if cols == 1 { 75 } else { 264 }).max(1);
            let line = if y < sy {
                (top + lines - 1 + delta).min(page.total_lines() - 1)
            } else {
                (top + lines - 1).saturating_sub(delta)
            };
            return page.focus(page.vertical(i, line));
        }
        let end = page.hit_test(x, y);
        if let Some(Action::Slide(i, _)) = target {
            return end.filter(|a| matches!(a, Action::Slide(j, _) if i == *j));
        }
        if end != target {
            return None;
        }
        if let Some(Action::Activate(i) | Action::Favorite(i)) = target {
            page.selected = i
        }
        target
    }
}
