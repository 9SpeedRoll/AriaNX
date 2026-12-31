//! A held direction moves a list of choices once per push on every stream page.
use super::*;

impl Rig {
    fn hold(&mut self, pad: Pad, frames: usize) {
        for _ in 0..frames {
            self.now += 10;
            self.pad.0.set(pad);
            let capture = self.input.sample(self.now);
            self.menu.frame(
                &mut self.input,
                capture,
                &self.sink,
                self.now,
                Size::default(),
                Size::new(1280, 720),
            );
        }
    }
    pub(super) fn focus(&mut self, action: Action) {
        for _ in 0..20 {
            if self.menu.model.focused() == Some(action) {
                return;
            }
            self.press(Down);
        }
        panic!("missing {action:?}");
    }
    /// Values shown by one row while a direction stays down for three seconds.
    fn push(&mut self, pad: Pad, action: Action) -> Vec<String> {
        let shown = |r: &Rig| {
            let rows = r.menu.model.rows();
            rows.into_iter()
                .find(|w| w.action == action)
                .unwrap()
                .detail
        };
        let mut seen = vec![shown(self)];
        for _ in 0..300 {
            self.hold(pad, 1);
            let next = shown(self);
            if seen.last() != Some(&next) {
                seen.push(next);
            }
            assert_eq!(self.menu.model.focused(), Some(action));
        }
        seen
    }
}

#[cfg(feature = "switch-renderer-restart")]
#[test]
fn one_shot_frame_controls_keep_focus_and_require_a_new_press() {
    for performance in [true, false] {
        let mut settings = Settings::default();
        settings.global.show_performance_tab = performance;
        let mut r = Rig::new(settings);
        r.menu.offer_frame_recovery();
        r.open();
        let page = if performance {
            Page::Performance
        } else {
            Page::Options
        };
        r.menu.model.select_tab(page);
        {
            let action = Action::SkipNextFrame;
            r.focus(action);
            for _ in 0..3 {
                r.frame([A]);
                assert_eq!(r.menu.model.page(), page);
                assert_eq!(r.menu.model.focused(), Some(action));
                // The open menu keeps HID. A pending action must not hide the rows.
                assert_eq!(r.menu.take_renderer_request(false), Some(action));
                r.now += 600;
                r.frame([A]);
                r.frame([]);
                assert_eq!(r.menu.take_renderer_request(false), None);
                assert_eq!(r.menu.model.focused(), Some(action));
            }
        }
        r.press(A);
        r.press(B);
        assert!(!r.menu.visible());
        assert_eq!(r.menu.take_renderer_request(true), None);
    }
}

fn directions() -> [(Pad, Pad); 2] {
    let stick = |x| Pad {
        left: [x, 0.],
        ..Default::default()
    };
    let dpad = |b: Button| Pad {
        buttons: [b].into(),
        ..Default::default()
    };
    [(stick(1.), stick(-1.)), (dpad(Right), dpad(Left))]
}

fn choices() -> Rig {
    let mut s = Settings::default();
    s.global.show_performance_tab = true;
    s.global.show_developer_options = true;
    let mut r = Rig::new(s);
    r.menu.model.caps.upscaling = true;
    r.menu.model.caps.switch_system_buttons = true;
    r.open();
    r.menu.model.select_tab(Page::Performance);
    if !r.menu.model.live().show_fps {
        r.activate(Action::ShowFps);
    }
    r.hold(Pad::default(), 2);
    r
}

#[test]
fn held_choices_move_once_per_push_on_every_page() {
    use Action::*;
    for (page, action) in [
        (Page::Quick, Pointer),
        (Page::Performance, LowLatency),
        (Page::Performance, StatsDetail),
        (Page::Performance, FpsPosition),
        (Page::MouseOptions, MouseHold),
        (Page::KeyboardOptions, KeyboardType),
        (Page::KeyboardOptions, KeyboardLocale),
        (Page::KeyboardOptions, KeyboardFingers),
        (Page::PictureOptions, Upscaling),
        (Page::Controllers, GuideSystem),
        (Page::Display, Rotate),
        (Page::Display, Scale),
    ] {
        for (right, left) in directions() {
            let mut r = choices();
            if r.menu.model.tabs().contains(&page) {
                r.menu.model.select_tab(page);
            } else {
                r.activate(Open(page));
                if r.menu.model.page() != page {
                    let parent = if page == Page::PictureOptions {
                        Page::Display
                    } else {
                        Page::Options
                    };
                    r.menu.model.select_tab(parent);
                    r.activate(Open(page));
                }
            }
            r.hold(Pad::default(), 2);
            assert_eq!(r.menu.model.page(), page);
            r.focus(action);
            let start = r.push(right, action);
            assert_eq!(start.len(), 2, "{action:?} ran away: {start:?}");
            // Reversing without passing through rest is a new push.
            let back = r.push(left, action);
            assert_eq!(back, [start[1].clone(), start[0].clone()], "{action:?}");
            // So is pushing the same way again after a release.
            for _ in 0..2 {
                r.hold(Pad::default(), 2);
                assert_eq!(r.push(right, action).len(), 2, "{action:?}");
            }
        }
    }
}

#[test]
fn a_fresh_push_still_wraps_the_touch_screen_modes() {
    for (right, left) in directions() {
        let mut r = choices();
        r.menu.model.select_tab(Page::Quick);
        r.focus(Action::Pointer);
        assert_eq!(r.menu.model.focused(), Some(Action::Pointer));
        let choice = |r: &Rig| r.menu.live().profile.pointer_mode.choice();
        let start = choice(&r);
        for (pad, step) in [(right, 1), (left, 3)] {
            for i in 1..=4 {
                r.hold(pad, 50);
                r.hold(Pad::default(), 2);
                assert_eq!(choice(&r), (start + i * step) % 4);
            }
        }
    }
}

#[test]
fn a_second_dpad_press_counts_before_the_first_is_released() {
    let mut r = choices();
    r.menu.model.select_tab(Page::Quick);
    r.focus(Action::Pointer);
    let choice = |r: &Rig| r.menu.live().profile.pointer_mode.choice();
    let start = choice(&r);
    r.frame([Right]);
    r.frame([Right]);
    r.frame([Right, Left]);
    assert_eq!(choice(&r), start);
}

#[test]
fn held_accept_changes_the_touch_screen_mode_once() {
    let mut r = choices();
    r.menu.model.select_tab(Page::Quick);
    r.focus(Action::Pointer);
    let accept = Pad {
        buttons: [A].into(),
        ..Default::default()
    };
    assert_eq!(r.push(accept, Action::Pointer).len(), 2);
}

#[test]
fn a_held_direction_stops_at_the_ends_of_the_keyboard_languages() {
    let stick = |y| Pad {
        left: [0., y],
        ..Default::default()
    };
    let dpad = |b: Button| Pad {
        buttons: [b].into(),
        ..Default::default()
    };
    for (down, up) in [(stick(1.), stick(-1.)), (dpad(Down), dpad(Up))] {
        let mut r = choices();
        r.menu.model.select_tab(Page::Quick);
        r.focus(Action::Open(Page::Keyboard));
        r.press(A);
        r.hold(Pad::default(), 2);
        r.press(Start);
        let selected = |r: &Rig| r.menu.page().unwrap().selected;
        let last = r.menu.page().unwrap().rows.len() - 1;
        assert!(last > 3);
        r.hold(down, 600);
        assert_eq!(selected(&r), last);
        r.hold(up, 600);
        assert_eq!(selected(&r), 0);
        // A new push wraps, as it does in the other lists.
        r.hold(Pad::default(), 2);
        r.hold(up, 1);
        assert_eq!(selected(&r), last);
    }
}
