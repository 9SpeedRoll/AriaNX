use artemis_input::*;
use TouchPhase::*;

fn contact(id: u32, phase: TouchPhase, x: f32, y: f32) -> Contact {
    Contact {
        id,
        phase,
        position: [x, y],
        mapped: Some([0.25, 0.5]),
    }
}

fn feed(input: &mut Input, ctx: TouchContext, contacts: &[Contact]) -> Vec<Event> {
    let mut events = vec![];
    for (n, c) in contacts.iter().enumerate() {
        assert!(input.contact(
            *c,
            ctx,
            n as u64,
            |d| d,
            |e| {
                events.push(e);
                true
            }
        ));
    }
    events
}

fn button(button: MouseButton, pressed: bool) -> Event {
    Event::MouseButton { button, pressed }
}

#[test]
fn normalized_settings_and_touch_profile_match_cpp_fixtures() {
    assert_eq!(PointerMode::from_legacy(true), PointerMode::MultiTouch);
    assert_eq!(
        PointerMode::from_legacy(false),
        PointerMode::TrackpadNatural
    );
    assert_eq!(
        PointerMode::from_name("multitouch"),
        Some(PointerMode::MultiTouch)
    );
    assert_eq!(PointerMode::from_name("shell-command"), None);
    let s = PointerSettings {
        sensitivity: [-4., 20.],
        scroll_sensitivity: 0.,
        drag_threshold: 500.,
        region: [0.9, 0.9, 0.1, 0.1],
        ..Default::default()
    }
    .normalized();
    assert_eq!(s.sensitivity, [0.1, 5.0]);
    assert_eq!((s.scroll_sensitivity, s.drag_threshold), (0.1, 64.));
    assert!(s.region[2] >= s.region[0] + 0.05 && s.region[3] >= s.region[1] + 0.05);
    let mut profile = TouchProfile::default();
    profile.validate().unwrap();
    assert_eq!((profile.landscape.len(), profile.portrait.len()), (16, 16));
    for item in &profile.landscape {
        assert_eq!(Binding::from_name(item.binding.name()), Some(item.binding));
    }
    assert_eq!(Binding::from_name("exec"), None);
    assert_eq!(
        profile.hit(false, [0.90, 0.70]).unwrap().binding,
        Binding::A
    );
    assert_eq!(profile.hit(true, [0.70, 0.10]).unwrap().binding, Binding::A);
    assert!(profile.hit(false, [0.5, 0.5]).is_none());
    profile.landscape[0].rect[0] = -1.;
    assert!(profile.validate().is_err());
}

#[test]
fn rejected_gesture_does_not_forget_a_successful_host_touch() {
    let mut input = Input::default();
    let mut ctx = TouchContext::default();
    ctx.pointer.mode = PointerMode::MultiTouch;
    ctx.keyboard_fingers = Some(1);
    assert!(!input.contact(
        contact(1, Down, 100., 10.),
        ctx,
        0,
        |d| d,
        |e| !matches!(e, Event::Gesture(_))
    ));
    assert_eq!(input.touch.count(), 1);
    let events = feed(&mut input, ctx, &[contact(1, Up, 100., 10.)]);
    assert_eq!(
        events,
        [Event::Touch {
            id: 1,
            phase: Up,
            position: [0.25, 0.5]
        }]
    );
}

#[test]
fn virtual_sticks_override_only_touched_axes_and_triggers_take_max() {
    let physical = Gamepad {
        flags: 1,
        triggers: [100, 50],
        left: [123, 0],
        right: [10, 20],
    };
    let touch = Gamepad {
        flags: 2,
        triggers: [200, 0],
        left: [-300, 400],
        right: [0, 0],
    };
    let result = physical.merge_virtual(touch, [true, false]);
    assert_eq!(
        result,
        Gamepad {
            flags: 3,
            triggers: [200, 50],
            left: [-300, 400],
            right: [10, 20]
        }
    );
}

#[test]
fn one_and_two_finger_taps_apply_independent_settings() {
    let mut input = Input::default();
    let mut ctx = TouchContext::default();
    let events = feed(
        &mut input,
        ctx,
        &[
            contact(1, Down, 120., 10.),
            contact(1, Move, 125., 10.),
            contact(1, Up, 125., 10.),
        ],
    );
    assert_eq!(events, [button(MouseButton::Left, true)]);
    assert!(input.poll_touch_hold(ctx, 25, |_| panic!()));
    let mut released = vec![];
    assert!(input.poll_touch_hold(ctx, 26, |e| {
        released.push(e);
        true
    }));
    assert_eq!(released, [button(MouseButton::Left, false)]);
    ctx.pointer.tap_to_click = false;
    let events = feed(
        &mut input,
        ctx,
        &[
            contact(1, Down, 120., 10.),
            contact(2, Down, 140., 20.),
            contact(1, Up, 120., 10.),
            contact(2, Up, 140., 20.),
        ],
    );
    assert_eq!(
        events,
        [
            button(MouseButton::Right, true),
            button(MouseButton::Right, false)
        ]
    );
    assert_eq!(input.touch.count(), 0);
}

#[test]
fn gaming_tap_drag_survives_physical_poll_and_disconnect_releases_once() {
    let mut input = Input::default();
    let mut ctx = TouchContext::default();
    ctx.pointer.mode = PointerMode::TrackpadGaming;
    ctx.mouse.speed_percent = 100;
    let events = feed(
        &mut input,
        ctx,
        &[
            contact(1, Down, 120., 10.),
            contact(1, Up, 120., 10.),
            contact(2, Down, 120., 10.),
            contact(2, Move, 140., 0.),
        ],
    );
    assert_eq!(
        events[2..],
        [button(MouseButton::Left, true), Event::MouseMove(40, -20)]
    );
    input
        .mouse
        .stream([false; 3], None, ctx.mouse, 5, |_| panic!());
    let mut released = vec![];
    input.disconnect(|e| {
        released.push(e);
        true
    });
    assert_eq!(released, [button(MouseButton::Left, false)]);
    input.disconnect(|_| panic!());
    assert_eq!(input.touch.count(), 0);
}

#[test]
fn rt_assisted_drag_moves_unless_the_raw_mouse_left_is_down() {
    let mut input = Input::default();
    let mut ctx = TouchContext::default();
    ctx.mouse.speed_percent = 100;
    let pad = Pad {
        buttons: [Button::Rt].into(),
        ..Pad::default()
    };
    let assist = Some((pad, [0.; 2]));
    feed(&mut input, ctx, &[contact(1, Down, 120., 10.)]);
    let mut buttons = vec![];
    assert!(input.mouse.stream([false; 3], assist, ctx.mouse, 1, |e| {
        buttons.push(e);
        true
    }));
    assert_eq!(buttons, [button(MouseButton::Left, true)]);
    assert_eq!(
        feed(&mut input, ctx, &[contact(1, Move, 140., 0.)]),
        [Event::MouseMove(40, -20)]
    );
    assert!(input
        .mouse
        .stream([true, false, false], assist, ctx.mouse, 2, |_| panic!()));
    assert!(feed(&mut input, ctx, &[contact(1, Move, 160., 0.)]).is_empty());
    assert!(input
        .mouse
        .stream([false; 3], assist, ctx.mouse, 3, |_| panic!()));
    assert_eq!(
        feed(&mut input, ctx, &[contact(1, Move, 180., 0.)]),
        [Event::MouseMove(40, 0)]
    );
    assert!(input.mouse.stream([false; 3], None, ctx.mouse, 4, |e| {
        buttons.push(e);
        true
    }));
    assert_eq!(buttons[1..], [button(MouseButton::Left, false)]);
}

#[test]
fn fractional_scroll_accumulates_reverses_and_resets_per_gesture() {
    let mut input = Input::default();
    let mut ctx = TouchContext::default();
    ctx.pointer.scroll_sensitivity = 0.5;
    let begin = [contact(1, Down, 0., 0.), contact(2, Down, 30., 0.)];
    let step = |y| contact(2, Move, 30., y);
    feed(&mut input, ctx, &begin);
    assert!(feed(&mut input, ctx, &[step(50.), step(0.), step(50.)]).is_empty());
    assert_eq!(
        feed(&mut input, ctx, &[step(100.), step(150.)]),
        [Event::Scroll(-1)]
    );
    feed(
        &mut input,
        ctx,
        &[contact(2, Up, 30., 150.), contact(1, Up, 0., 0.)],
    );
    feed(&mut input, ctx, &begin);
    assert!(feed(&mut input, ctx, &[step(50.)]).is_empty());
    assert!(!input.contact(
        step(100.),
        ctx,
        10,
        |v| v,
        |e| {
            assert_eq!(e, Event::Scroll(-1));
            false
        }
    ));
    assert_eq!(
        feed(&mut input, ctx, &[step(100.), step(100.), step(0.)]),
        [Event::Scroll(-1), Event::Scroll(1)]
    );
}

#[test]
fn two_finger_scroll_uses_25_pixel_steps_and_resets() {
    let mut input = Input::default();
    let mut ctx = TouchContext::default();
    let events = [
        contact(1, Down, 0., 0.),
        contact(2, Down, 20., 0.),
        contact(2, Move, 20., 49.),
        contact(2, Move, 20., 50.),
        contact(1, Move, 0., 100.),
        contact(1, Up, 0., 100.),
        contact(2, Up, 20., 50.),
    ];
    assert_eq!(
        feed(&mut input, ctx, &events),
        [Event::Scroll(-1), Event::Scroll(-1)]
    );
    ctx.mouse.invert_scroll = true;
    ctx.pointer.scroll_sensitivity = 2.;
    assert_eq!(
        feed(&mut input, ctx, &events),
        [Event::Scroll(2), Event::Scroll(2)]
    );
}

#[test]
fn swipe_overlay_and_keyboard_gestures_are_local() {
    let mut input = Input::default();
    let mut ctx = TouchContext::default();
    ctx.pointer.mode = PointerMode::Disabled;
    let swipe = [
        contact(1, Down, 90., 10.),
        contact(1, Move, 201., 10.),
        contact(1, Move, 205., 10.),
        contact(1, Up, 205., 10.),
    ];
    assert_eq!(
        feed(&mut input, ctx, &swipe),
        [Event::Gesture(Gesture::OpenOverlay)]
    );
    ctx.controller_connected = true;
    ctx.keyboard_open = true;
    assert_eq!(
        feed(&mut input, ctx, &swipe),
        [Event::Gesture(Gesture::HideKeyboard)]
    );
    ctx.keyboard_open = false;
    assert_eq!(
        feed(
            &mut input,
            ctx,
            &[
                contact(1, Down, 0., 0.),
                contact(2, Down, 0., 0.),
                contact(3, Down, 0., 0.)
            ]
        ),
        [Event::Gesture(Gesture::ShowKeyboard)]
    );
}

#[test]
fn multitouch_cancels_on_exit_and_disconnect_retries_only_live_contacts() {
    let mut input = Input::default();
    let mut ctx = TouchContext::default();
    ctx.pointer.mode = PointerMode::MultiTouch;
    let outside = Contact {
        mapped: None,
        ..contact(1, Move, 1., 1.)
    };
    let events = feed(
        &mut input,
        ctx,
        &[
            contact(1, Down, 0., 0.),
            contact(2, Down, 0., 0.),
            outside,
            contact(1, Up, 1., 1.),
        ],
    );
    assert_eq!(events.len(), 3);
    assert_eq!(
        events[2],
        Event::Touch {
            id: 1,
            phase: Cancel,
            position: [0.; 2]
        }
    );
    assert!(!input.disconnect(|_| false));
    let mut released = vec![];
    assert!(input.disconnect(|e| {
        released.push(e);
        true
    }));
    assert_eq!(
        released,
        [Event::Touch {
            id: 2,
            phase: Cancel,
            position: [0.; 2]
        }]
    );
    input.disconnect(|_| panic!());
}

#[test]
fn absolute_swapped_and_unsupported_multitouch_release_outside_bars() {
    for (mode, b) in [
        (PointerMode::AbsoluteSwapped, MouseButton::Right),
        (PointerMode::MultiTouch, MouseButton::Left),
    ] {
        let mut input = Input::default();
        let mut ctx = TouchContext::default();
        ctx.pointer.mode = mode;
        ctx.native_touch = false;
        let events = feed(
            &mut input,
            ctx,
            &[
                contact(1, Down, 100., 50.),
                Contact {
                    mapped: None,
                    ..contact(1, Up, 0., 0.)
                },
            ],
        );
        assert_eq!(
            events,
            [
                Event::MousePosition {
                    position: [320, 360],
                    size: [1280, 720]
                },
                button(b, true),
                button(b, false)
            ]
        );
        input.disconnect(|_| panic!());
    }
}
