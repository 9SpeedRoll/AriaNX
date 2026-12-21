use artemis_input::*;
use Button::*;

fn record(events: &mut Vec<Event>) -> impl FnMut(Event) -> bool + '_ {
    |e| {
        events.push(e);
        true
    }
}
fn key(code: u16, pressed: bool) -> Event {
    Event::Key {
        code,
        pressed,
        modifiers: 0,
    }
}
fn mouse(button: MouseButton, pressed: bool) -> Event {
    Event::MouseButton { button, pressed }
}

#[test]
fn disconnection_and_arrival_retry_until_accepted() {
    let mut pads = Controllers::default();
    let mapping = Mapping::default();
    let raw = [Pad {
        buttons: [A].into(),
        ..Default::default()
    }];
    let mut events = vec![];
    assert!(!pads.update(&raw, &mapping, false, |_| false));
    assert!(pads.update(&raw, &mapping, false, record(&mut events)));
    assert_eq!(events[0], Event::Arrival { slot: 0, mask: 1 });
    assert!(!pads.update(&[], &mapping, false, |_| false));
    assert!(pads.update(&[], &mapping, false, record(&mut events)));
    assert_eq!(
        events[2],
        Event::Gamepad {
            slot: 0,
            mask: 0,
            state: Gamepad::default()
        }
    );
    assert!(pads.update(&[], &mapping, false, record(&mut events)));
    assert_eq!(events.len(), 3);
}

#[test]
fn overlay_mouse_speed_button_swap_scroll_pacing_and_release() {
    let settings = MouseSettings {
        swap_sticks: true,
        swap_buttons: true,
        invert_scroll: true,
        speed_percent: 100,
        ..Default::default()
    };
    let mut state = Mouse::default();
    let mut events = vec![];
    let mut pad = Pad {
        buttons: [Rb, Rt].into(),
        right: [0.5, 0.05],
        left: [0.0, 1.0],
        ..Default::default()
    };
    state.overlay(pad, settings, 0, record(&mut events));
    pad.right = [0.0; 2];
    state.overlay(pad, settings, 50, record(&mut events));
    assert_eq!(
        events,
        [Event::MouseMove(25, 0), mouse(MouseButton::Right, true)]
    );
    state.overlay(pad, settings, 51, record(&mut events));
    state.overlay(Pad::default(), settings, 52, record(&mut events));
    assert_eq!(
        events[2..],
        [Event::Scroll(-1), mouse(MouseButton::Right, false)]
    );
}

#[test]
fn trackpad_assist_and_physical_mouse_share_buttons() {
    assert!(PointerMode::TrackpadNatural.mouse_assist(1, false));
    assert!(!PointerMode::TrackpadGaming.mouse_assist(1, true));
    assert!(!PointerMode::TrackpadNatural.mouse_assist(2, false));
    assert!(!PointerMode::MultiTouch.mouse_assist(1, false));
    let mut state = Mouse::default();
    let mut events = vec![];
    let pad = Pad {
        buttons: [Rt].into(),
        left: [0.0, 0.3],
        right: [0.0, 0.1],
        ..Default::default()
    };
    let settings = MouseSettings::default();
    state.stream(
        [false; 3],
        Some((pad, [0.4, 0.0])),
        settings,
        0,
        record(&mut events),
    );
    state.stream(
        [true, false, false],
        None,
        settings,
        500,
        record(&mut events),
    );
    state.stream([false; 3], None, settings, 501, record(&mut events));
    state.click(MouseButton::Right, record(&mut events));
    assert_eq!(
        events,
        [
            mouse(MouseButton::Left, true),
            mouse(MouseButton::Left, false),
            mouse(MouseButton::Right, true),
            mouse(MouseButton::Right, false)
        ]
    );
}

#[test]
fn disconnect_retries_failed_releases_and_cancels_pending_timer() {
    let mut input = Input::default();
    input.keyboard.shortcut(&[162, 86], 0, |_| true).unwrap();
    input.mouse.buttons([true; 3], |_| true);
    let mut events = vec![];
    let failed = mouse(MouseButton::Middle, false);
    assert!(!input.release_all(1, |e| {
        events.push(e);
        e != failed
    }));
    assert_eq!(
        events,
        [
            Event::Gamepad {
                slot: 0,
                mask: 1,
                state: Gamepad::default()
            },
            mouse(MouseButton::Left, false),
            failed,
            mouse(MouseButton::Right, false),
            key(86, false),
            key(162, false)
        ]
    );
    assert!(input.release_all(1, record(&mut events)));
    assert!(input.release_all(1, record(&mut events)));
    input.keyboard.poll(100, record(&mut events));
    assert_eq!(events[6..], [failed]);
}

#[test]
fn desktop_motion_carries_fractional_deltas_and_filters_wheel_jitter() {
    let mut state = Mouse::default();
    let mut events = vec![];
    state.movement(0.5, -0.25, record(&mut events));
    state.movement(0.5, -0.75, record(&mut events));
    state.wheel(0.1, 0.0, 0, record(&mut events));
    state.wheel(0.1, 0.5, 5, record(&mut events));
    state.wheel(1.0, 0.0, 10, record(&mut events));
    state.wheel(0.25, 0.0, 611, record(&mut events));
    state.wheel(0.5, 0.0, 620, record(&mut events));
    assert_eq!(
        events,
        [
            Event::MouseMove(1, -1),
            Event::HighResScroll {
                horizontal: false,
                delta: 60
            },
            Event::HighResScroll {
                horizontal: true,
                delta: 90
            }
        ]
    );
}

#[test]
fn game_stream_flags_and_independent_swaps() {
    let mapping = Mapping::default();
    for (button, flag) in [
        (Up, 1),
        (Down, 2),
        (Left, 4),
        (Right, 8),
        (Start, 16),
        (Back, 32),
        (Lsb, 64),
        (Rsb, 128),
        (Lb, 256),
        (Rb, 512),
        (Guide, 1024),
        (A, 4096),
        (B, 8192),
        (X, 16384),
        (Y, 32768),
    ] {
        let pad = Pad {
            buttons: [button].into(),
            ..Pad::default()
        };
        assert_eq!(mapping.gamepad(pad, Gamepad::default(), false).flags, flag);
    }
    let buttons = Buttons::from([A, X]);
    assert_eq!(buttons.swap_faces(true, false), [B, X].into());
    assert_eq!(buttons.swap_faces(false, true), [A, Y].into());
    assert_eq!(buttons.remap(&[(A, X), (X, B)]), [X, B].into());
    assert_eq!(buttons.remap(&[(A, Y), (X, Y)]), [Y].into());
    let raw = Pad {
        buttons,
        ..Pad::default()
    };
    let mut switch = Mapping {
        switch: true,
        ..Default::default()
    };
    assert_eq!(switch.gamepad(raw, Gamepad::default(), false).flags, 0xa000);
    switch.layout = vec![(A, B), (B, A), (X, Y), (Y, X)];
    assert_eq!(switch.gamepad(raw, Gamepad::default(), false).flags, 0x5000);
}

#[test]
fn guide_uses_mapped_buttons_and_suppresses_one_release_frame() {
    let mapping = Mapping {
        layout: vec![(X, Back)],
        guide: [Back, Start].into(),
        ..Default::default()
    };
    let mut raw = Pad {
        buttons: [X, Start, A, Lt, Rt].into(),
        left: [0.5, -1.0],
        triggers: [0.5, 0.0],
        ..Default::default()
    };
    let guide = mapping.gamepad(raw, Gamepad::default(), false);
    assert_eq!(guide.flags, 0x400);
    assert_eq!(guide.triggers, [127, 255]);
    assert_eq!(guide.left, [16383, 32767]);
    raw.buttons = [Start, A].into();
    let release = mapping.gamepad(raw, guide, false);
    assert_eq!(release.flags, 0);
    assert_eq!(mapping.gamepad(raw, release, false).flags, 0x1010);
    raw.buttons = [Guide, A].into();
    assert_eq!(mapping.gamepad(raw, release, false).flags, 0x1400);
}

#[test]
fn topology_release_resume_and_primary_mouse_assist() {
    assert_eq!(
        (launch_mask(0), connected_mask(0), connected_mask(99)),
        (1, 0, 31)
    );
    let mut pads = Controllers::default();
    let mut events = vec![];
    let mapping = Mapping {
        deadzones: [0.2, 0.2],
        ..Default::default()
    };
    let raw = Pad {
        buttons: [Rt, B].into(),
        left: [0.1, 0.1],
        right: [0.0, 0.6],
        ..Default::default()
    };
    pads.update(&[raw; 2], &mapping, true, record(&mut events));
    assert_eq!(events[0], Event::Arrival { slot: 0, mask: 3 });
    assert_eq!(events[1], Event::Arrival { slot: 1, mask: 3 });
    assert_eq!(
        events[2],
        Event::Gamepad {
            slot: 0,
            mask: 3,
            state: Gamepad {
                flags: 0x2000,
                ..Default::default()
            }
        }
    );
    let Event::Gamepad { state, .. } = events[3] else {
        panic!()
    };
    assert_eq!(state.left, [0, 0]);
    assert!((state.right[1] + 16383).abs() < 20);
    assert_eq!(state.triggers, [0, 255]);
    events.clear();
    pads.update(&[raw; 2], &mapping, true, record(&mut events));
    assert!(events.is_empty());
    pads.update(&[raw], &mapping, false, record(&mut events));
    assert_eq!(
        events[0],
        Event::Gamepad {
            slot: 1,
            mask: 1,
            state: Gamepad::default()
        }
    );
    assert_eq!(
        events[1],
        Event::Gamepad {
            slot: 0,
            mask: 1,
            state
        }
    );
    pads.release_all(1, record(&mut events));
    pads.update(&[raw], &mapping, false, record(&mut events));
    assert_eq!(events[3], events[1]);
}

#[test]
fn raw_chords_rearm_only_after_release() {
    let mut menu = MenuChords::default();
    let mut tick = |buttons: Buttons, system, t| {
        menu.update(
            buttons,
            MenuChords::default_overlay(),
            Chord {
                buttons: [X, Lb].into(),
                hold_seconds: 1,
            },
            system,
            t,
        )
    };
    let both = [Back, Start, X, Lb].into();
    assert_eq!(tick(both, false, 0), OpenMenus::default());
    assert!(tick(both, false, 1).overlay);
    assert_eq!(tick(both, false, 999), OpenMenus::default());
    assert!(tick(both, false, 1000).mouse);
    assert_eq!(tick(both, false, 2000), OpenMenus::default());
    assert!(tick([].into(), true, 2001).overlay);
    assert!(!tick(both, true, 2002).overlay);
    assert!(tick(both, true, 2003).overlay);
    assert!(!menu.escape(true, 0));
    assert!(menu.escape(true, 2000));
    assert!(!menu.escape(true, 3000));
    assert!(!menu.escape(false, 3001));
}

#[test]
fn shortcut_symbols_and_input_limits() {
    for (name, vk) in [
        ("win", 91),
        ("CMD", 91),
        ("super", 91),
        ("f24", 135),
        ("a", 65),
        ("OEM-plus", 187),
        ("oem period", 190),
        ("0", 48),
    ] {
        assert_eq!(virtual_key(name), Some(vk));
        assert_eq!(virtual_key(&key_symbol(vk).unwrap()), Some(vk));
    }
    for invalid in ["powershell.exe", "F0", "F25", "F4garbage"] {
        assert_eq!(virtual_key(invalid), None);
    }
    use ShortcutError::*;
    assert_eq!(validate_shortcut("", &[65]), Err(MissingName));
    assert_eq!(validate_shortcut("name", &[]), Err(Empty));
    assert_eq!(validate_shortcut("name", &[65; 9]), Err(TooLong));
    assert_eq!(validate_shortcut("name", &[65, 65]), Err(Duplicate(65)));
    assert_eq!(
        validate_shortcut("name", &[0x1234]),
        Err(UnknownKey(0x1234))
    );
}

#[test]
fn presets_and_quick_rows_match_host() {
    use HostDeviceOs::*;
    for os in [Windows, MacOS, Linux] {
        let presets = standard_shortcuts(os);
        let menu = shortcut_menu(os);
        assert_eq!(presets.len(), if os == Windows { 14 } else { 13 });
        for s in presets {
            validate_shortcut(s.name, s.keys).unwrap();
        }
        assert!(!menu.contains(&MOVE_LEFT) && !menu.contains(&MOVE_RIGHT));
        assert_eq!(menu.iter().any(|s| s.id == "game_bar"), os == Windows);
        let find = |id: &str| *menu.iter().find(|s| s.id == id).unwrap();
        assert_eq!(
            find("paste").keys,
            if os == MacOS { &[91, 86] } else { &[162, 86] }
        );
        assert_eq!(
            find("close_window").keys,
            if os == MacOS { &[91, 81] } else { &[164, 115] }
        );
        assert_eq!(
            find("meta").name,
            match os {
                Windows => "Start menu",
                Linux => "Super key",
                MacOS => "Command menu",
            }
        );
        assert_eq!(find("task_switcher").keys, &[162, 164, 9]);
    }
    use QuickAction as Q;
    assert_eq!(
        quick_actions(None),
        [
            Q::Mouse,
            Q::MouseSpeed,
            Q::Keyboard,
            Q::MoveLeft,
            Q::MoveRight,
            Q::ToggleTouch,
            Q::HostShortcuts,
            Q::Volume
        ]
    );
    let rows = quick_actions(Some(ServerCommands {
        restart: Some(3),
        reset_display: None,
    }));
    assert_eq!(
        rows[7..],
        [Q::RestartServer(3), Q::ServerCommands, Q::Volume]
    );
    assert_eq!(rows[7].shortcut(), None);
    assert_eq!(volume_percent(0.5, true), 250);
    assert_eq!(
        PointerMode::Absolute.toggle().toggle(),
        PointerMode::MultiTouch
    );
}

#[test]
fn move_window_timing_and_reverse_release() {
    for (row, arrow) in [(QuickAction::MoveLeft, 37), (QuickAction::MoveRight, 39)] {
        let mut keys = Keyboard::default();
        let mut events = vec![];
        keys.shortcut(row.shortcut().unwrap().keys, 20, record(&mut events))
            .unwrap();
        keys.poll(69, record(&mut events));
        assert_eq!(events, [key(91, true), key(160, true), key(arrow, true)]);
        keys.poll(70, record(&mut events));
        assert_eq!(
            events[3..],
            [key(arrow, false), key(160, false), key(91, false)]
        );
        keys.release_all(record(&mut events));
        assert_eq!(events.len(), 6);
    }
}

#[test]
fn partial_press_failure_rolls_back_and_failed_release_retries() {
    let mut keys = Keyboard::default();
    let mut events = vec![];
    assert_eq!(
        keys.shortcut(MOVE_LEFT.keys, 0, |event| {
            events.push(event);
            event != key(37, true) && event != key(160, false)
        }),
        Err(ShortcutError::SendFailed)
    );
    assert_eq!(
        events,
        [
            key(91, true),
            key(160, true),
            key(37, true),
            key(160, false),
            key(91, false)
        ]
    );
    keys.poll(1, record(&mut events));
    assert_eq!(events[5], key(160, false));
    keys.poll(100, record(&mut events));
    assert_eq!(events.len(), 6);
}

#[test]
fn failed_physical_and_screen_releases_retry_until_accepted() {
    let mut keys = Keyboard::default();
    let ctrl_up = Event::Key {
        code: 162,
        pressed: false,
        modifiers: 1,
    };
    assert!(keys.physical(162, true, 3, |_| true));
    assert!(!keys.physical(162, false, 1, |_| false));
    assert!(!keys.poll(1, |e| {
        assert_eq!(e, ctrl_up);
        false
    }));
    let mut events = vec![];
    assert!(keys.poll(2, record(&mut events)));
    assert!(keys.screen(&[160], |_| true));
    assert!(!keys.screen(&[], |_| false));
    assert!(keys.poll(3, record(&mut events)));
    assert_eq!(events, [ctrl_up, key(160, false)]);
    assert!(keys.poll(4, |_| panic!()));
    assert!(keys.release_all(|_| panic!()));
}

#[test]
fn rejected_ctrl_release_precedes_later_key_down_even_between_polls() {
    let mut keys = Keyboard::default();
    assert!(keys.physical(162, true, 2, |_| true));
    assert!(!keys.physical(162, false, 0, |_| false));
    assert_eq!(
        keys.shortcut(&[65], 0, |e| {
            assert_eq!(e, key(162, false));
            false
        }),
        Err(ShortcutError::SendFailed)
    );
    let mut events = vec![];
    assert!(keys.physical(66, true, 0, record(&mut events)));
    assert_eq!(events, [key(162, false), key(66, true)]);
    assert!(keys.poll(50, |_| panic!()));
}

#[test]
fn repeating_paste_before_expiry_retriggers_v_and_extends_ctrl() {
    let mut keys = Keyboard::default();
    let mut events = vec![];
    for now in [0, 20] {
        keys.shortcut(&[162, 86], now, record(&mut events)).unwrap();
    }
    assert_eq!(
        events,
        [key(162, true), key(86, true), key(86, false), key(86, true)]
    );
    assert!(keys.poll(50, |_| panic!()));
    assert!(keys.poll(70, record(&mut events)));
    assert_eq!(events[4..], [key(86, false), key(162, false)]);
}

#[test]
fn retrigger_failed_up_cannot_report_success_or_extend_the_chord() {
    let mut keys = Keyboard::default();
    keys.shortcut(&[162, 86], 0, |_| true).unwrap();
    assert_eq!(
        keys.shortcut(&[162, 86], 20, |e| {
            assert_eq!(e, key(86, false));
            false
        }),
        Err(ShortcutError::SendFailed)
    );
    let mut events = vec![];
    assert!(keys.poll(21, record(&mut events)));
    assert_eq!(events, [key(86, false)]);
    assert!(keys.poll(50, record(&mut events)));
    assert_eq!(events[1..], [key(162, false)]);
}

#[test]
fn user_held_action_cannot_be_stolen_by_a_shortcut() {
    let mut keys = Keyboard::default();
    for physical in [true, false] {
        if physical {
            keys.physical(86, true, 0, |_| true);
        } else {
            keys.screen(&[86], |_| true);
        }
        assert_eq!(
            keys.shortcut(&[162, 86], 0, |_| panic!()),
            Err(ShortcutError::KeyHeld(86))
        );
        assert!(keys.poll(50, |_| panic!()));
        let mut events = vec![];
        keys.release_all(record(&mut events));
        assert_eq!(events, [key(86, false)]);
    }
}

#[test]
fn overlay_repeats_and_changed_modifiers_get_fresh_action_edges() {
    let mut keys = Keyboard::default();
    let mut events = vec![];
    keys.shortcut(&[162, 37], 0, |_| true).unwrap();
    keys.overlay_key(37, 10, record(&mut events)).unwrap();
    keys.overlay_key(37, 40, record(&mut events)).unwrap();
    assert_eq!(
        events,
        [
            key(37, false),
            key(162, false),
            key(37, true),
            key(37, false),
            key(37, true)
        ]
    );
    assert!(keys.poll(139, |_| panic!()));
    assert!(keys.poll(140, record(&mut events)));
    assert_eq!(events[5..], [key(37, false)]);
}

#[test]
fn failed_retrigger_down_keeps_only_the_original_modifier_deadline() {
    let mut keys = Keyboard::default();
    let mut events = vec![];
    keys.shortcut(&[162, 86], 0, |_| true).unwrap();
    assert_eq!(
        keys.shortcut(&[162, 86], 20, |e| {
            events.push(e);
            e != key(86, true)
        }),
        Err(ShortcutError::SendFailed)
    );
    assert_eq!(events, [key(86, false), key(86, true)]);
    assert!(keys.poll(50, record(&mut events)));
    assert_eq!(events[2..], [key(162, false)]);
    assert!(keys.release_all(|_| panic!()));
}

#[test]
fn physical_and_screen_keys_survive_shortcut_until_their_own_release() {
    let mut keys = Keyboard::default();
    let mut events = vec![];
    assert_eq!(glfw_to_vk(341), 162);
    assert_eq!(glfw_to_vk(301), 123);
    keys.physical(162, true, 2, record(&mut events));
    keys.shortcut(&[162, 86], 0, record(&mut events)).unwrap();
    keys.screen(&[86], record(&mut events));
    keys.poll(50, record(&mut events));
    assert_eq!(
        events,
        [
            Event::Key {
                code: 162,
                pressed: true,
                modifiers: 2
            },
            key(86, true)
        ]
    );
    keys.screen(&[], record(&mut events));
    keys.physical(162, false, 0, record(&mut events));
    assert_eq!(events[2..], [key(86, false), key(162, false)]);
}

#[test]
fn onscreen_modifiers_bracket_touches_and_failed_changes_retry() {
    let mut keys = Keyboard::default();
    let mut events = vec![];
    assert!(!keys.screen(&[65, 160], |e| {
        events.push(e);
        e != key(65, true)
    }));
    keys.screen(&[65, 160], record(&mut events));
    keys.screen(&[], record(&mut events));
    assert_eq!(
        events,
        [
            key(160, true),
            key(65, true),
            key(65, true),
            key(65, false),
            key(160, false)
        ]
    );
}

#[test]
fn keyboard_overlay_bindings_hold_for_100ms() {
    assert_eq!(overlay_action(X, false), Some(OverlayAction::ShowKeyboard));
    assert_eq!(overlay_action(B, true), Some(OverlayAction::HideKeyboard));
    for (button, code) in [(X, 8), (Y, 32), (Lb, 37), (Rb, 39)] {
        assert_eq!(overlay_action(button, true), Some(OverlayAction::Key(code)));
        let mut keys = Keyboard::default();
        let mut events = vec![];
        keys.overlay_key(code, 1, record(&mut events)).unwrap();
        keys.poll(100, record(&mut events));
        assert_eq!(events, [key(code, true)]);
        keys.poll(101, record(&mut events));
        assert_eq!(events[1], key(code, false));
    }
}
