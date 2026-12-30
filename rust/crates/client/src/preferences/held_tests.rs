//! Held directions on the home settings and profile pages, through the same
//! repeat filter, limits and event loop as the Switch window.
use super::*;
use crate::nav_repeat::Repeat;

const LEFT: u64 = 1;
const UP: u64 = 2;
const RIGHT: u64 = 4;
const DOWN: u64 = 8;

struct Held {
    /// Buttons held for three seconds each.
    script: Vec<u64>,
    repeat: Repeat,
    room: Room,
    previous: u64,
    now: u64,
    /// Focused row and value on every poll, grouped by script step.
    seen: Vec<Vec<(usize, String)>>,
}

impl Applets for Held {
    fn keyboard(&mut self, _: &KeyboardRequest) -> Result<Reply<String>> {
        panic!("unexpected keyboard")
    }
    fn capture(&mut self) -> Result<Reply<u64>> {
        panic!("unexpected capture")
    }
}
impl Surface for Held {
    fn show_page(&mut self, page: &Page) -> bool {
        self.room = Room::new(page);
        true
    }
    fn limit(&mut self, room: Room) {
        self.room = room;
    }
    fn print_console(&self, _: &str) -> bool {
        unreachable!()
    }
    fn needs_resize(&self) -> bool {
        false
    }
    fn held(&self) -> u64 {
        self.previous
    }
    fn next(&mut self, page: &mut Page) -> Option<Action> {
        let step = (self.now / 3000) as usize;
        let row = &page.rows[page.selected];
        if !self.now.is_multiple_of(3000) {
            // The page now shows the result of the previous poll.
            self.seen[step].push((page.selected, format!("{}{:?}", row.detail, row.toggle)));
        }
        let Some(&held) = self.script.get(step) else {
            return Some(Action::Buttons(u64::MAX));
        };
        let down = held & !self.previous;
        self.previous = held;
        let keys = self.repeat.poll(down, held, self.room, self.now);
        self.now += 8;
        (keys != 0).then_some(Action::Buttons(keys))
    }
}

fn run(menu: &mut Preferences, lib: &mut Library, held: &[u64]) -> Vec<Vec<(usize, String)>> {
    let mut screen = Held {
        script: held.to_vec(),
        repeat: Repeat::default(),
        room: Room::default(),
        previous: 0,
        now: 0,
        seen: vec![vec![]; held.len() + 1],
    };
    let title = menu.display().rows[menu.menu.focused_row()].label.clone();
    let done = drive(menu, lib, &mut screen, None, &mut |_, _, _| Ok(true));
    assert!(!done.unwrap_or_else(|e| panic!("{title}: {e}")));
    screen.seen.truncate(held.len());
    for step in &mut screen.seen {
        step.dedup();
    }
    screen.seen
}

type Open = fn(&Library, usize) -> Option<Preferences>;
const SURFACES: [Open; 2] = [
    |lib, tab| {
        let mut menu = Preferences::settings(lib).unwrap();
        (tab < menu.display().tabs.len()).then(|| {
            menu.menu_mut().select_tab(tab);
            menu
        })
    },
    |lib, tab| {
        let mut menu = Preferences::profiles_at(lib, 0, ProfileAction::Edit).unwrap();
        (tab < menu.display().tabs.len().max(1)).then(|| {
            menu.menu_mut().select_tab(tab);
            menu
        })
    },
];

fn fixture(tag: &str) -> Test {
    let mut fixture = Test::new(tag);
    fixture.lib.settings.global.show_developer_options = true;
    let id = fixture.lib.profiles.list()[0].id.clone();
    fixture.lib.profiles.select_for_host("pc.local", &id);
    fixture
}

#[test]
fn held_choices_move_once_per_push_in_settings_and_profiles() {
    let mut fixture = fixture("held-choices");
    for (surface, open) in SURFACES.into_iter().enumerate() {
        let mut stepped = 0;
        for tab in 0.. {
            let Some(menu) = open(&fixture.lib, tab) else {
                break;
            };
            for (i, row) in menu.display().rows.iter().enumerate() {
                // The last mapping choice opens the layout editor.
                if row.disabled || row.percent.is_some() || row.label == "Keys mapping layout" {
                    continue;
                }
                for source in [12, 16, 20] {
                    let (left, right) = (LEFT << source, RIGHT << source);
                    let mut menu = open(&fixture.lib, tab).unwrap();
                    if !menu.menu.focus_row(i) {
                        continue;
                    }
                    let seen = run(
                        &mut menu,
                        &mut fixture.lib,
                        // Reverse at once, release, then push twice more.
                        &[right, left, 0, right, 0, right],
                    );
                    let what = (surface, tab, &row.label, source);
                    for (step, values) in seen.iter().enumerate() {
                        assert!(values.len() <= 2, "{what:?} step {step}: {values:?}");
                        assert!(
                            values.iter().all(|v| v.0 == i),
                            "{what:?} row {i}: {seen:?}"
                        );
                    }
                    stepped += usize::from(seen.iter().flatten().any(|v| v.1 != seen[0][0].1));
                }
            }
        }
        assert!(
            stepped >= 30,
            "surface {surface} only changed {stepped} rows"
        );
    }
}

#[test]
fn held_scrolling_stops_at_both_ends_in_settings_and_profiles() {
    let mut fixture = fixture("held-lists");
    for open in SURFACES {
        for tab in 0.. {
            let Some(menu) = open(&fixture.lib, tab) else {
                break;
            };
            let last = menu.display().rows.len() - 1;
            for source in [12, 16] {
                let mut menu = open(&fixture.lib, tab).unwrap();
                let (up, down) = (UP << source, DOWN << source);
                let seen = run(&mut menu, &mut fixture.lib, &[down, down, up, up, 0, up]);
                let rows = |i: usize| seen[i].iter().map(|v| v.0).collect::<Vec<_>>();
                assert!(
                    rows(0).is_sorted() && rows(1).is_sorted(),
                    "tab {tab}: {seen:?}"
                );
                assert!(rows(2).is_sorted_by(|a, b| a >= b), "tab {tab}: {seen:?}");
                assert!(rows(3).is_sorted_by(|a, b| a >= b), "tab {tab}: {seen:?}");
                if last > 0 {
                    assert!(
                        rows(5).iter().max() > rows(4).last(),
                        "tab {tab} must still wrap"
                    );
                }
            }
        }
    }
}

#[test]
fn held_scrolling_stops_at_both_ends_of_an_open_option_list() {
    let mut fixture = fixture("held-options");
    let home = fixture.lib.home().to_owned();
    let mut menu = Preferences::settings(&fixture.lib).unwrap();
    assert!(menu.menu.focus_row(1));
    menu.dispatch(Command::Accept, &mut fixture.lib, &home, &mut Native)
        .unwrap();
    let last = menu.display().rows.len() - 1;
    assert!((2..12).contains(&last), "not an option list");
    let (up, down) = (UP << 16, DOWN << 16);
    let seen = run(&mut menu, &mut fixture.lib, &[down, up, 0, up]);
    assert_eq!(seen[0].last().unwrap().0, last);
    assert_eq!(seen[1].last().unwrap().0, 0);
    // A new push still wraps to the last option.
    assert_eq!(seen[3].iter().map(|v| v.0).max(), Some(last));
}
