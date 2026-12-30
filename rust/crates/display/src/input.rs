use crate::{
    scroll::{Pan, Position},
    Layout, Page,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Focus(usize),
    Activate(usize),
    Favorite(usize),
    /// One of the buttons that share a row.
    RowButton(usize, usize),
    Adjust(usize, i8),
    /// Absolute position in thousandths, so 500 kbps bitrate steps remain reachable.
    Slide(usize, u16),
    Tab(usize),
    /// Last visible sidebar item after a swipe. Focus stays unchanged.
    ScrollTabs(usize),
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
            self.scroll = None;
            return Some(Action::Back);
        }
        if let Some(focus) = self.stop_scroll() {
            return Some(focus);
        }
        if self.pairing.is_some() {
            return None;
        }
        if self.confirmation.is_some() {
            if self.save_touch && down == 1 << 10 {
                return Some(Action::Buttons(down));
            }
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
        if dir & 10 != 0 {
            let up = dir & 2 != 0;
            // Plain text has no focus to move. Scroll on the first press.
            let i = if !up && cols == 1 && self.rows.iter().all(|r| r.disabled) {
                i.max(crate::layout::LIST_SLOTS - 1)
                    .min(self.rows.len() - 1)
            } else {
                i
            };
            return self.focus(if cols == 1 {
                crate::step(i, self.rows.len(), up, |i| self.rows[i].continued)
            } else if up {
                i.saturating_sub(cols)
            } else {
                i + cols
            });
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
    Link(bool),
}

impl Page {
    fn touch_mode(&self) -> TouchMode {
        if let Some(link) = &self.link {
            // A touch started on a waiting screen cannot connect a new PC.
            return TouchMode::Link(link.phase == crate::LinkPhase::Ready);
        }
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
    pan: Pan,
}

impl Touch {
    /// Untimed callers get drag and release without a velocity estimate.
    pub fn sample(&mut self, page: &mut Page, point: Option<(usize, usize)>) -> Option<Action> {
        self.sample_at(page, point, 0)
    }

    pub fn scrolling(&self) -> bool {
        self.pan.position.is_some()
    }

    /// Restore a moving viewport when rebuilding the same page.
    pub fn apply_scroll(&self, page: &mut Page) {
        page.scroll = self.pan.position;
    }

    /// Poll with monotonic milliseconds, including None after lift until
    /// scrolling stops. Reset on page replacement or controller input.
    pub fn sample_at(
        &mut self,
        page: &mut Page,
        point: Option<(usize, usize)>,
        now: u64,
    ) -> Option<Action> {
        let action = self.update(page, point, now);
        self.apply_scroll(page);
        action
    }

    fn update(
        &mut self,
        page: &mut Page,
        point: Option<(usize, usize)>,
        now: u64,
    ) -> Option<Action> {
        let mode = page.touch_mode();
        if mode != TouchMode::Page {
            self.pan = Pan::default();
        }
        // Latch cancellation until lift, even if the original page returns.
        if self.start.is_some_and(|(_, _, _, start)| start != mode) {
            self.motion = Motion::Cancelled;
        }
        if let Some((x, y)) = point {
            self.last = (x, y);
            let Some((sx, sy, target, _)) = self.start else {
                self.start = Some((x, y, page.hit_test(x, y), mode));
                self.motion = if self.scrolling() {
                    Motion::Swipe
                } else {
                    Motion::Still
                };
                self.pan.begin(now, y.min(720) as i32);
                return None;
            };
            let (dx, dy) = (sx.abs_diff(x), sy.abs_diff(y));
            match self.motion {
                Motion::Still if dx.max(dy) <= 16 => return None,
                Motion::Still if dy >= dx || !matches!(target, Some(Action::Slide(..))) => {
                    self.motion = Motion::Swipe;
                    if mode == TouchMode::Page && dy >= dx {
                        let tabs = matches!(target, Some(Action::Tab(_)));
                        if tabs || page.boxes().any(|(_, r)| r.contains(sx, sy)) {
                            self.pan.position = Position::start(page, tabs);
                            self.pan.track(page, now, y.min(720) as i32);
                        }
                    }
                    return None;
                }
                Motion::Swipe => {
                    self.pan.track(page, now, y.min(720) as i32);
                    return None;
                }
                Motion::Cancelled => return None,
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
        let Some((sx, sy, target, _)) = self.start.take() else {
            return self.pan.tick(page, now);
        };
        let (x, y) = self.last;
        if matches!(self.motion, Motion::Sliding(_) | Motion::Cancelled) {
            return None;
        }
        if matches!(self.motion, Motion::Swipe) {
            if self.scrolling() {
                return self
                    .pan
                    .release(page, now, sy.min(720) as i32 - y.min(720) as i32);
            }
            if mode != TouchMode::Page || sy.abs_diff(y) < 48 || sx.abs_diff(x) > sy.abs_diff(y) {
                return None;
            }
            if matches!(target, Some(Action::Tab(_))) && !page.focus_tab_swipes {
                return page.buttons(if y < sy { 0x80 } else { 0x40 });
            }
            return None;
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
