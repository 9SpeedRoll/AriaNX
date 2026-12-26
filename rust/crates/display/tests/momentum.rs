use artemis_display::{Action, Confirmation, Frame, Layout, Mode, Page, Renderer, Touch};

fn list() -> Page {
    Page::rows("Settings", (0..60).map(|i| format!("Option {i}")))
}

fn flick(t: &mut Touch, p: &mut Page, x: usize) {
    // 1500 px/s over 80 ms. Same-timestamp samples simulate an input burst.
    for (ms, y) in [(0, 500), (40, 460), (40, 440), (80, 380)] {
        assert_eq!(t.sample_at(p, Some((x, y)), ms), None);
    }
    assert_eq!(t.sample_at(p, None, 90), None);
    assert!(t.scrolling());
}

#[test]
fn coast_is_independent_of_poll_rate_and_commits_focus_once() {
    for step in [8, 17, 67, 1200] {
        let mut p = list();
        let mut t = Touch::default();
        flick(&mut t, &mut p, 540);
        assert_eq!(p.visible_rows(), 1..9);
        assert_eq!(p.selected, 0);
        let mut first = 1;
        let mut actions = vec![];
        for ms in (90..=1300).step_by(step) {
            actions.extend(t.sample_at(&mut p, None, ms));
            assert!(p.visible_rows().start >= first);
            first = p.visible_rows().start;
        }
        // 120 px dragged + 375 px under constant deceleration -> 7 rows.
        assert_eq!(actions, [Action::Focus(13)]);
        assert_eq!(p.visible_rows(), 7..14);
        assert!(!t.scrolling());
        assert_eq!(p.buttons(1), Some(Action::Activate(13)));
    }
}

#[test]
fn hold_before_lift_drops_velocity_and_new_touch_brakes_without_clicking() {
    let mut p = list();
    let mut t = Touch::default();
    t.sample_at(&mut p, Some((400, 500)), 0);
    t.sample_at(&mut p, Some((400, 350)), 60);
    assert_eq!(t.sample_at(&mut p, None, 400), Some(Action::Focus(8)));
    assert_eq!(t.sample_at(&mut p, None, 1200), None);

    let mut p = list();
    flick(&mut t, &mut p, 400);
    t.sample_at(&mut p, None, 180);
    let stopped = p.scroll_position();
    assert_eq!(t.sample_at(&mut p, Some((400, 130)), 190), None);
    assert_eq!(t.sample_at(&mut p, Some((400, 130)), 350), None);
    assert_eq!(p.scroll_position(), stopped);
    assert_eq!(t.sample_at(&mut p, None, 360), None);
    assert!(matches!(
        t.sample_at(&mut p, None, 600),
        Some(Action::Focus(9..=10))
    ));
    assert_eq!(t.sample_at(&mut p, None, 2600), None);
    assert_eq!(
        p.hit_test(400, 130),
        Some(Action::Activate(p.visible_rows().start))
    );
}

#[test]
fn sidebar_flick_only_reveals_tabs_and_modal_cancels_inertia() {
    let mut p = list();
    p.tabs = (0..30).map(|i| i.to_string()).collect();
    p.focus_tab_swipes = true;
    let mut t = Touch::default();
    flick(&mut t, &mut p, 100);
    assert_eq!(
        t.sample_at(&mut p, None, 1000),
        Some(Action::ScrollTabs(13))
    );
    assert_eq!((p.tab, p.selected), (0, 0));
    flick(&mut t, &mut p, 500);
    p.confirmation = Some(Confirmation {
        message: "Save?".into(),
        accept: "Yes".into(),
        cancel: "No".into(),
    });
    assert_eq!(t.sample_at(&mut p, None, 200), None);
    p.confirmation = None;
    assert_eq!(t.sample_at(&mut p, None, 2000), None);
    assert!(!t.scrolling());
    assert_eq!(p.selected, 0);
}

#[test]
fn fast_input_does_not_erase_velocity_and_back_interrupts_a_flick() {
    let mut p = list();
    let mut t = Touch::default();
    for ms in 0..=60 {
        t.sample_at(&mut p, Some((300, 500 - 2 * ms as usize)), ms);
    }
    assert_eq!(t.sample_at(&mut p, None, 61), None);
    t.sample_at(&mut p, None, 320);
    assert!(p.visible_rows().start > 4);
    assert_eq!(p.buttons(2), Some(Action::Back));
    assert_eq!(p.scroll_position(), None);
    assert_eq!(p.selected, 0);
}

#[test]
fn reverse_flick_clamps_to_top_and_outward_flick_preserves_selection() {
    let mut p = list();
    p.selected = 11;
    let mut t = Touch::default();
    for (ms, y) in [(0, 200), (20, 252), (40, 322)] {
        assert_eq!(t.sample_at(&mut p, Some((200, y)), ms), None);
    }
    assert_eq!(t.sample_at(&mut p, None, 45), None);
    assert_eq!(t.sample_at(&mut p, None, 2000), Some(Action::Focus(6)));
    assert_eq!(p.visible_rows(), 0..7);

    p.selected = 2;
    t.sample_at(&mut p, Some((200, 200)), 2200);
    t.sample_at(&mut p, Some((200, 290)), 2250);
    assert_eq!(t.sample_at(&mut p, None, 2260), None);
    assert!(!t.scrolling());
    assert_eq!(p.buttons(1), Some(Action::Activate(2)));
}

#[test]
fn partial_rows_are_clipped_in_both_display_modes() {
    let mut renderer = Renderer::default();
    for mode in [Mode::Handheld, Mode::Docked] {
        for layout in [Layout::List, Layout::Overlay, Layout::Grid] {
            let mut p = list();
            p.layout = layout;
            if layout == Layout::Grid {
                p.applications(true);
            }
            let mut still = Frame::new(mode);
            renderer.draw(&mut still, &p);
            let mut t = Touch::default();
            flick(&mut t, &mut p, 220);
            let mut moving = Frame::new(mode);
            renderer.draw(&mut moving, &p);
            let (w, h) = mode.dimensions();
            let row = |y| y * h / 720 * w * 4;
            assert_eq!(&still.rgba()[..row(90)], &moving.rgba()[..row(90)]);
            assert_eq!(&still.rgba()[row(646)..], &moving.rgba()[row(646)..]);
            assert!(still.rgba()[row(120)..row(604)] != moving.rgba()[row(120)..row(604)]);
            assert!(matches!(
                t.sample_at(&mut p, None, 1500),
                Some(Action::Focus(_))
            ));
            assert!(p.visible_rows().contains(&p.selected));
        }
    }
}
