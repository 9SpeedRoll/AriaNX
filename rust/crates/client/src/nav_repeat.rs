//! Repeat a held direction in menus. Fresh presses always pass through, so
//! lists can still wrap or change a value on purpose.
use crate::slider::{interval_ms, DELAY_MS};
use artemis_display::{Layout, Page};

const LEFT: u64 = 1;
const UP: u64 = 2;
const RIGHT: u64 = 4;
const DOWN: u64 = 8;
// The D-pad and both sticks report the same nibble.
const SOURCES: [u32; 3] = [12, 16, 20];

/// Where focus may still move on the page currently shown.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub(crate) struct Room(u64);

impl Room {
    /// For menus that skip disabled rows, so a held direction cannot wrap past
    /// trailing notes. `new` still scrolls through disabled text.
    pub(crate) fn enabled(page: &Page) -> Self {
        let mut room = Self::new(page);
        let list = page.confirmation.is_none()
            && page.pairing.is_none()
            && (page.tab_focus.is_none() || page.tabs.is_empty());
        if let Some(i) = page.selected().filter(|_| list) {
            if page.rows[..i].iter().all(|r| r.disabled) {
                room.0 &= !UP;
            }
            if page.rows[i + 1..].iter().all(|r| r.disabled) {
                room.0 &= !DOWN;
            }
        }
        room
    }

    pub(crate) fn new(page: &Page) -> Self {
        if page.confirmation.is_some() || page.pairing.is_some() {
            return Self(0);
        }
        if let Some(tab) = page.tab_focus.filter(|_| !page.tabs.is_empty()) {
            return Self(vertical(tab, page.tabs.len()));
        }
        let Some(i) = page.selected() else {
            return Self(0);
        };
        let mut room = vertical(i, page.rows.len());
        // In a list, left and right change a value or the page. One press each.
        if page.layout == Layout::Grid {
            room |= LEFT | RIGHT;
        }
        Self(room)
    }
}

fn vertical(i: usize, len: usize) -> u64 {
    (if i > 0 { UP } else { 0 }) | if i + 1 < len { DOWN } else { 0 }
}

fn nibble(keys: u64) -> u64 {
    SOURCES.iter().fold(0, |n, s| n | keys >> s) & 15
}

#[derive(Default)]
pub(crate) struct Repeat {
    key: u64,
    start: u64,
    next: u64,
}

impl Repeat {
    /// `down` holds new presses and `held` the buttons still down after them.
    /// Late polls give one step, never a burst.
    pub(crate) fn poll(&mut self, mut down: u64, held: u64, room: Room, now: u64) -> u64 {
        if down == u64::MAX {
            self.key = 0;
            return down;
        }
        if self.key != 0 && held & self.key != 0 && !is_grid(room) {
            // A thumb holding the stick up or down drifts sideways. Do not let
            // that change a value while scrolling.
            for source in [16, 20] {
                if self.key >> source & (UP | DOWN) != 0 {
                    down &= !((LEFT | RIGHT) << source);
                }
            }
        }
        if down != 0 {
            let single = down.count_ones() == 1 && nibble(down) != 0;
            self.key = if single { down } else { 0 };
            self.start = now;
            self.next = now + DELAY_MS;
            return down;
        }
        if self.key == 0 {
            return 0;
        }
        let others = held & !self.key & !(15 << 12 | 15 << 16 | 15 << 20);
        if held & self.key == 0 || others != 0 {
            self.key = 0;
            return 0;
        }
        if now < self.next {
            return 0;
        }
        self.next = now + interval_ms(now - self.start);
        // Stop at the first or last item. Another press can wrap.
        if nibble(self.key) & room.0 == 0 {
            return 0;
        }
        self.key
    }
}

fn is_grid(room: Room) -> bool {
    room.0 & LEFT != 0
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAD_DOWN: u64 = 1 << 15;
    const STICK_DOWN: u64 = 1 << 19;
    const STICK_LEFT: u64 = 1 << 16;
    const A: u64 = 1;

    fn list(selected: usize) -> Page {
        let mut page = Page::rows("", (0..40).map(|i| i.to_string()));
        page.selected = selected;
        page
    }

    #[test]
    fn dpad_and_stick_move_once_then_repeat_and_speed_up() {
        for key in [PAD_DOWN, STICK_DOWN, 1 << 23] {
            let mut r = Repeat::default();
            let room = Room::new(&list(3));
            assert_eq!(r.poll(key, key, room, 0), key);
            let times: Vec<u64> = (8..3000)
                .step_by(8)
                .filter(|&t| r.poll(0, key, room, t) == key)
                .collect();
            assert_eq!(times[0], 352);
            let gaps: Vec<_> = times.windows(2).map(|w| w[1] - w[0]).collect();
            assert!(gaps[..10].iter().all(|&g| g == 104));
            assert!(gaps[gaps.len() - 10..].iter().all(|&g| g == 64));
            assert_eq!(r.poll(0, 0, room, 3008), 0);
            assert_eq!(r.poll(0, key, room, 9000), 0);
        }
    }

    #[test]
    fn a_stall_gives_one_step_and_ends_do_not_wrap() {
        let mut r = Repeat::default();
        let room = Room::new(&list(38));
        r.poll(PAD_DOWN, PAD_DOWN, room, 0);
        assert_eq!(r.poll(0, PAD_DOWN, room, 5000), PAD_DOWN);
        assert_eq!(r.poll(0, PAD_DOWN, room, 5001), 0);
        let last = Room::new(&list(39));
        assert_eq!(r.poll(0, PAD_DOWN, last, 6000), 0);
        // A fresh press still reaches the menu, which may wrap.
        assert_eq!(r.poll(PAD_DOWN, PAD_DOWN, last, 6100), PAD_DOWN);
    }

    #[test]
    fn only_directions_repeat_and_other_buttons_end_the_hold() {
        let room = Room::new(&list(3));
        let mut r = Repeat::default();
        assert_eq!(r.poll(A, A, room, 0), A);
        assert_eq!(r.poll(0, A, room, 1000), 0);
        r.poll(PAD_DOWN, PAD_DOWN, room, 2000);
        assert_eq!(r.poll(A, A | PAD_DOWN, room, 2100), A);
        assert_eq!(r.poll(0, PAD_DOWN, room, 4000), 0);
        assert_eq!(r.poll(u64::MAX, 0, room, 4100), u64::MAX);
    }

    #[test]
    fn sideways_drift_is_ignored_in_lists_and_values_never_repeat() {
        let room = Room::new(&list(3));
        let mut r = Repeat::default();
        r.poll(STICK_DOWN, STICK_DOWN, room, 0);
        let both = STICK_DOWN | STICK_LEFT;
        assert_eq!(r.poll(STICK_LEFT, both, room, 100), 0);
        assert_eq!(r.poll(0, both, room, 400), STICK_DOWN);
        assert_eq!(r.poll(0, 0, room, 450), 0);
        assert_eq!(r.poll(STICK_LEFT, STICK_LEFT, room, 500), STICK_LEFT);
        assert_eq!(r.poll(0, STICK_LEFT, room, 2000), 0);

        let mut grid = list(3);
        grid.layout = Layout::Grid;
        let room = Room::new(&grid);
        assert_eq!(r.poll(STICK_LEFT, STICK_LEFT, room, 3000), STICK_LEFT);
        assert_eq!(r.poll(0, STICK_LEFT, room, 3400), STICK_LEFT);
    }

    #[test]
    fn held_directions_stop_at_the_edges_of_the_app_grid() {
        for source in [12, 16, 20] {
            let mut page = list(0);
            page.rows.truncate(5);
            page.layout = Layout::Grid;
            let mut r = Repeat::default();
            let mut previous = 0;
            let mut now = 0;
            for (key, end) in [(RIGHT << source, 4), (LEFT << source, 0)] {
                let mut last = page.selected;
                for _ in 0..500 {
                    let keys = r.poll(key & !previous, key, Room::new(&page), now);
                    page.buttons(keys);
                    assert!(page.selected.abs_diff(last) <= 1);
                    (previous, last) = (key, page.selected);
                    now += 8;
                }
                assert_eq!(page.selected, end);
            }
        }
    }

    #[test]
    fn a_menu_that_skips_disabled_rows_ends_at_the_last_enabled_one() {
        let mut page = list(37);
        page.rows[0].disabled = true;
        page.rows[38].disabled = true;
        page.rows[39].disabled = true;
        assert_eq!(Room::new(&page), Room(UP | DOWN));
        assert_eq!(Room::enabled(&page), Room(UP));
        page.selected = 1;
        assert_eq!(Room::enabled(&page), Room(DOWN));
    }

    #[test]
    fn dialogs_and_a_focused_sidebar_use_their_own_limits() {
        let mut page = list(3);
        page.tabs = vec!["a".into(), "b".into()];
        page.tab_focus = Some(1);
        assert_eq!(Room::new(&page), Room(UP));
        page.confirmation = Some(artemis_display::Confirmation {
            message: String::new(),
            cancel: String::new(),
            accept: String::new(),
        });
        assert_eq!(Room::new(&page), Room(0));
    }
}
