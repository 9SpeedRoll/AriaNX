//! Scroll the results panel beside the menu. The left stick and D-pad keep
//! moving through the menu, and a finger controls the side it first touched.
use super::*;
use crate::benchmarks::chart::Area;
use artemis_overlay::ResultPage;
use artemis_pad::Peripherals;
use std::sync::Arc;

/// Left edge of the results panel.
const PANEL_X: u32 = 570;
/// Lines per ZL or ZR press. Leaves some of the last view on screen.
const JUMP: usize = 5;

#[derive(Default)]
pub(super) struct Scroller {
    shown: Option<Arc<ResultPage>>,
    max: usize,
    line: usize,
    touch: display::Touch,
    finger: Option<u32>,
    /// The panel owns this contact, even after a second finger cancels it.
    owned: bool,
    direction: i8,
    held_since: u64,
    repeat: u64,
    triggers: [bool; 2],
}

impl Scroller {
    fn page(&self) -> display::Page {
        let mut page = display::Page::reader("", self.max, self.line);
        self.touch.apply_scroll(&mut page);
        page
    }

    fn stop(&mut self) {
        if self.touch.scrolling() {
            let mut page = self.page();
            page.stop_scroll();
            self.line = page.reader_line();
        }
        self.touch = Default::default();
        self.finger = None;
    }

    /// Returns true while the panel owns the finger on the screen.
    /// `free` means the menu is not using the current contact.
    pub fn update(
        &mut self,
        m: &mut Overlay,
        pad: Pad,
        raw: &Peripherals,
        free: bool,
        now: u64,
    ) -> bool {
        let result = m.active_result().filter(|_| m.page().dashboard());
        let Some(result) = result else {
            // Keep a contact that began here away from the menu until it lifts.
            let owned = self.owned && raw.touch_count != 0;
            if self.shown.is_some() || self.owned {
                *self = Self {
                    owned,
                    ..Self::default()
                };
                m.result_scroll = 0;
            }
            return owned;
        };
        if !self.shown.as_ref().is_some_and(|p| Arc::ptr_eq(p, result)) {
            *self = Self {
                max: Area::PANEL.max_scroll(result),
                shown: Some(result.clone()),
                owned: self.owned && raw.touch_count != 0,
                triggers: [Button::Lt, Button::Rt].map(|b| pad.buttons.has(b)),
                ..Self::default()
            };
        }

        let last = self.max.div_ceil(display::LIST_PITCH);
        let step = self.buttons(pad, now);
        if step != 0 {
            self.stop();
            self.line = self.line.saturating_add_signed(step).min(last);
        }

        let down = raw.touch_count != 0;
        let finger = raw.touches[0];
        if down && !self.owned && free && finger.x >= PANEL_X {
            self.owned = true;
            self.finger = Some(finger.id);
        }
        if self.owned || self.touch.scrolling() {
            let ours = raw.touch_count == 1 && self.finger == Some(finger.id);
            if down && self.owned && !ours {
                // A second finger or a button press cancels the swipe.
                self.stop();
            } else {
                // The reader covers the whole panel height at any width.
                let point =
                    (down && self.owned).then_some((640, (finger.y as usize).clamp(112, 632)));
                let mut page = self.page();
                self.touch.sample_at(&mut page, point, now);
                self.line = page.reader_line().min(last);
            }
            if !down {
                self.owned = false;
                self.finger = None;
            }
        }
        m.result_scroll = self.page().scrolled().min(self.max);
        self.owned
    }

    fn buttons(&mut self, pad: Pad, now: u64) -> isize {
        let mut step = 0;
        for (i, (button, jump)) in [(Button::Lt, -1), (Button::Rt, 1)].into_iter().enumerate() {
            let held = pad.buttons.has(button);
            if held && !self.triggers[i] {
                step += jump * JUMP as isize;
            }
            self.triggers[i] = held;
        }
        let [x, y] = pad.right;
        let past = if self.direction != 0 { 0.4 } else { 0.6 };
        let direction = if y.abs() > past && y.abs() > x.abs() {
            y.signum() as i8
        } else {
            0
        };
        if direction != self.direction {
            self.direction = direction;
            self.held_since = now;
            self.repeat = now.saturating_add(crate::slider::DELAY_MS);
            step += isize::from(direction);
        } else if direction != 0 && now >= self.repeat {
            self.repeat = now.saturating_add(crate::slider::interval_ms(
                now.saturating_sub(self.held_since),
            ));
            step += isize::from(direction);
        }
        step
    }
}
