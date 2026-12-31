use super::*;
use artemis_input::{Gesture, Motors};
use artemis_pad::{Finger, Peripherals, Sample};
use artemis_stream::{Controller, TouchPhase};
use std::{cell::RefCell, rc::Rc};

mod timing;

#[derive(Default)]
struct Devices {
    pads: Vec<Sample>,
    history: Vec<Pad>,
    raw: Peripherals,
    motors: Vec<Motors>,
}

#[derive(Clone, Default)]
struct Fake(Rc<RefCell<Devices>>);

impl Backend for Fake {
    fn previous_pad(&self, device: u32, index: u32) -> Option<Pad> {
        if device != 1 {
            return None;
        }
        self.0.borrow().history.get(index as usize).copied()
    }
    fn sample(&mut self, out: &mut [Sample; MAX_CONTROLLERS]) -> usize {
        let d = self.0.borrow();
        out[..d.pads.len()].copy_from_slice(&d.pads);
        d.pads.len()
    }
    fn peripherals(&mut self) -> Peripherals {
        self.0.borrow().raw
    }
    fn rumble(&mut self, _: u32, m: Motors) -> bool {
        self.0.borrow_mut().motors.push(m);
        true
    }
    fn suspend(&mut self) -> bool {
        true
    }
}

impl Fake {
    fn session(&self, s: &Settings, p: &Profile) -> PlayingInput<Self> {
        PlayingInput::new(Pads::new(self.clone()), s, p)
    }
    fn players(&self, players: &[Buttons]) {
        self.0.borrow_mut().pads = players
            .iter()
            .enumerate()
            .map(|(i, &buttons)| Sample {
                device: i as u32 + 1,
                pad: Pad {
                    buttons,
                    ..Default::default()
                },
                ..Default::default()
            })
            .collect();
    }
    fn touch(&self, points: &[[u32; 2]]) {
        let raw = &mut self.0.borrow_mut().raw;
        raw.touch_count = points.len() as u32;
        for (i, &[x, y]) in points.iter().enumerate() {
            raw.touches[i] = Finger { id: i as u32, x, y };
        }
    }
}

const SCREEN: Size = Size::new(1280, 720);

fn states(input: &mut PlayingInput<Fake>, ms: u64) -> Vec<Controller> {
    forward_at(input, 0, ms)
        .0
        .into_iter()
        .filter_map(|event| {
            if let Input::Controller(c) = event {
                Some(c)
            } else {
                None
            }
        })
        .collect()
}

#[test]
fn hold_then_tap_is_a_release_and_new_press_in_the_same_poll() {
    use Button::*;
    for key in [
        Y, A, B, X, Up, Down, Left, Right, Lb, Rb, Lt, Rt, Lsb, Rsb, Start, Back,
    ] {
        let d = Fake::default();
        let s = Settings::default();
        let mut input = d.session(&s, &s.stream);
        d.players(&[[key].into()]);
        input.sample(0);
        let held = states(&mut input, 0).pop().unwrap();
        assert!(held.buttons != 0 || held.triggers != [0; 2]);
        input.sample(1000);
        assert!(states(&mut input, 1000).is_empty());
        // Release at 1005, re-press at 1010. No waiting for a later poll.
        d.0.borrow_mut().history = vec![Pad::default()];
        input.sample(1012);
        let tap = states(&mut input, 1012);
        assert_eq!(tap.len(), 2, "{key:?}");
        assert_eq!((tap[0].buttons, tap[0].triggers), (0, [0; 2]));
        assert_eq!(tap[1], held);
        d.0.borrow_mut().history.clear();
        d.players(&[Buttons::default()]);
        input.sample(1040);
        assert_eq!(states(&mut input, 1040), [tap[0]]);
    }
}

#[test]
fn rejected_history_still_attempts_the_current_release_without_replaying() {
    let d = Fake::default();
    let s = Settings::default();
    let mut input = d.session(&s, &s.stream);
    d.players(&[[Button::Y].into()]);
    input.sample(0);
    states(&mut input, 0);
    d.players(&[Buttons::default()]);
    d.0.borrow_mut().history = vec![Pad {
        buttons: [Button::A].into(),
        ..Default::default()
    }];
    input.sample(20);
    let mut attempts = vec![];
    assert!(!input.submit(
        20,
        0,
        Size::new(960, 720),
        SCREEN,
        |packet| {
            if let Input::Controller(c) = packet {
                attempts.push(c.buttons);
                return c.buttons == 0;
            }
            true
        },
        |_| {}
    ));
    assert_eq!(attempts.len(), 2);
    assert_ne!(attempts[0], 0);
    assert_eq!(attempts[1], 0);
    assert!(states(&mut input, 21).is_empty());
}

#[test]
fn a_stick_sweep_does_not_queue_a_backlog_of_old_positions() {
    let d = Fake::default();
    let s = Settings::default();
    let mut input = d.session(&s, &s.stream);
    d.players(&[Buttons::default()]);
    d.0.borrow_mut().pads[0].pad.left = [0.5, 0.];
    input.sample(0);
    states(&mut input, 0);
    d.0.borrow_mut().history = (1..=15)
        .map(|i| Pad {
            left: [0.5 + i as f32 * 0.03, 0.],
            ..Default::default()
        })
        .collect();
    d.0.borrow_mut().pads[0].pad.left = [1., 0.];
    input.sample(80);
    let packets = states(&mut input, 80);
    assert_eq!(packets.len(), 1);
    assert_eq!(packets[0].left, [32767, 0]);
}

#[test]
fn rapid_y_and_stick_flicks_survive_an_input_gap_once() {
    let d = Fake::default();
    let s = Settings::default();
    let mut input = d.session(&s, &s.stream);
    let y = [Button::Y].into();
    d.players(&[y, [Button::A].into()]);
    input.sample(56);
    let first = states(&mut input, 56);
    let held = first.iter().find(|c| c.number == 0).unwrap().buttons;
    assert_ne!(held, 0);
    // The same Y state at 56 and 76 ms hides a 10 ms release. Neither
    // stick is deflected at the polling boundaries. Player two stays held.
    d.0.borrow_mut().history = vec![
        Pad::default(),
        Pad {
            left: [1., -1.],
            right: [-1., 1.],
            ..Default::default()
        },
        Pad {
            buttons: y,
            ..Default::default()
        },
    ];
    input.sample(76);
    let actual = states(&mut input, 76);
    assert_eq!(actual.len(), 3);
    assert!(actual.iter().all(|c| c.number == 0 && c.active_mask == 3));
    assert_eq!(
        [actual[0].buttons, actual[1].buttons, actual[2].buttons],
        [0, 0, held]
    );
    assert_eq!(actual[1].left, [32767, 32767]);
    assert_eq!(actual[1].right, [-32767, -32767]);
    assert_eq!(actual[2].left, [0, 0]);
    assert_eq!(actual[2].right, [0, 0]);
    assert!(states(&mut input, 77).is_empty());
}

#[test]
fn history_uses_saved_mapping_and_respects_local_chords_pause_and_replacement() {
    let d = Fake::default();
    let mut s = Settings::default();
    s.mapping_layouts.push(settings::MappingLayout {
        title: "Custom".into(),
        mapping: [("11".into(), "1".into())].into(),
    });
    s.stream.mapping_layout_title = "Custom".into();
    let mut input = d.session(&s, &s.stream);
    d.players(&[Buttons::default()]);
    let tap = Pad {
        buttons: [Button::Y].into(),
        ..Default::default()
    };
    d.0.borrow_mut().history = vec![tap];
    input.sample(0);
    assert!(states(&mut input, 0).iter().all(|c| c.buttons == 0));
    input.sample(20);
    let events = states(&mut input, 20);
    assert_eq!(
        events.iter().map(|c| c.buttons).collect::<Vec<_>>(),
        [Button::Lb as u32, 0]
    );
    d.0.borrow_mut().history = vec![
        Pad {
            buttons: [Button::Back, Button::Start].into(),
            ..Default::default()
        },
        tap,
    ];
    input.sample(40);
    assert!(states(&mut input, 40).is_empty());
    d.0.borrow_mut().history = vec![tap];
    assert!(input.pause(|_| true));
    input.sample(60);
    assert!(states(&mut input, 60).iter().all(|c| c.buttons == 0));
    d.0.borrow_mut().pads[0].device = 2;
    input.sample(80);
    assert!(states(&mut input, 80).iter().all(|c| c.buttons == 0));
}

fn forward(s: &mut PlayingInput<Fake>, features: u32) -> (Vec<Input>, Vec<LocalEvent>) {
    forward_at(s, features, 100)
}

fn forward_at(
    s: &mut PlayingInput<Fake>,
    features: u32,
    now: u64,
) -> (Vec<Input>, Vec<LocalEvent>) {
    let mut sent = vec![];
    let mut events = vec![];
    assert!(s.submit(
        now,
        features,
        Size::new(960, 720),
        SCREEN,
        |i| {
            sent.push(i);
            true
        },
        |e| events.push(e)
    ));
    (sent, events)
}

fn controller(s: &mut PlayingInput<Fake>) -> Controller {
    s.sample(1);
    forward(s, 0)
        .0
        .into_iter()
        .rev()
        .find_map(|i| {
            if let Input::Controller(c) = i {
                Some(c)
            } else {
                None
            }
        })
        .unwrap()
}

#[test]
fn guide_pulse_merges_with_solo_directions_and_touch_then_expires_on_replacement() {
    let d = Fake::default();
    d.players(&[Buttons::default()]);
    {
        let mut devices = d.0.borrow_mut();
        devices.pads[0].single_joycon = true;
        devices.pads[0].pad.left = [0.8, -0.9];
    }
    let p = Profile {
        swap_stick_to_dpad: true,
        ..Default::default()
    };
    let mut input = d.session(&Settings::default(), &p);
    input
        .set_virtual_pad(Some(TouchProfile::default()))
        .unwrap();
    input.sample(0);
    forward(&mut input, 0);
    d.touch(&[[1170, 520]]);
    input.sample(99);
    input.pulse_guide(99);
    let pressed = controller(&mut input);
    assert_eq!(
        pressed.buttons,
        Button::Right as u32 | Button::Up as u32 | Button::A as u32 | Button::Guide as u32
    );
    assert_eq!(pressed.left, [0, 0]);
    d.0.borrow_mut().pads[0] = Sample {
        device: 123,
        ..Default::default()
    };
    let replacement = controller(&mut input);
    assert_eq!(replacement.buttons, Button::A as u32);
    d.touch(&[]);
    assert_eq!(controller(&mut input).buttons, 0);
}

#[test]
fn guide_shortcut_tracks_player_one_and_retries_a_congested_release() {
    let d = Fake::default();
    d.players(&[[Button::Lb].into(), [Button::Rb].into()]);
    let mut input = d.session(&Settings::default(), &Profile::default());
    input.sample(50);
    forward(&mut input, 0);
    input.pulse_guide(100);
    let mut reports = vec![];
    let mut step = |input: &mut PlayingInput<Fake>, now, accept: bool| {
        input.sample(now);
        input.submit(
            now,
            0,
            SCREEN,
            SCREEN,
            |e| {
                if let Input::Controller(c) = e {
                    assert_eq!(c.number, 0);
                    reports.push((now, c.buttons));
                    return accept;
                }
                true
            },
            |_| {},
        )
    };
    assert!(step(&mut input, 100, true));
    assert!(step(&mut input, 199, true));
    assert!(!step(&mut input, 200, false));
    assert!(step(&mut input, 201, true));
    let lb = Button::Lb as u32;
    assert_eq!(
        reports,
        [(100, lb | Button::Guide as u32), (200, lb), (201, lb)]
    );

    input.pulse_guide(225);
    assert!(input.pause(|_| true));
    assert_eq!(controller(&mut input).buttons & Button::Guide as u32, 0);
}

#[test]
fn named_mapping_beats_global_and_guide_uses_mapped_buttons() {
    let d = Fake::default();
    let mut s = Settings::default();
    s.global.current_mapping_layout = 1;
    s.global.guide_key_buttons = vec![1, 7];
    s.mapping_layouts.push(settings::MappingLayout {
        title: "Custom".into(),
        mapping: [("13".into(), "1".into()), ("999".into(), "0".into())].into(),
    });
    let p = Profile {
        mapping_layout_title: "Custom".into(),
        swap_ui_ab: true,
        ..Default::default()
    };
    let mut input = d.session(&s, &p);
    d.players(&[[Button::A].into()]);
    assert_eq!(controller(&mut input).buttons, Button::Lb as u32);
    d.players(&[[Button::A, Button::Back].into()]);
    assert_eq!(controller(&mut input).buttons, Button::Guide as u32);
    d.players(&[[Button::A].into()]);
    let mut builtin = d.session(&s, &Profile::default());
    assert_eq!(controller(&mut builtin).buttons, Button::A as u32);
    let p = Profile {
        mapping_layout_title: s.builtin_layout_titles[0].clone(),
        ..p
    };
    assert_eq!(controller(&mut d.session(&s, &p)).buttons, Button::B as u32);
    assert_eq!(s.global.current_mapping_layout, 1);
}

#[test]
fn translated_layout_titles_select_physical_buttons_and_respect_custom_names() {
    let d = Fake::default();
    let mut s = Settings::default();
    let [default, swap] = artemis_locale::Catalog::new("fr", "")
        .unwrap()
        .builtin_layout_titles();
    d.players(&[[Button::A].into()]);
    let mut p = Profile {
        mapping_layout_title: swap.clone(),
        ..Default::default()
    };
    assert_eq!(controller(&mut d.session(&s, &p)).buttons, Button::A as u32);
    s.global.current_mapping_layout = 1;
    p.mapping_layout_title = default;
    assert_eq!(controller(&mut d.session(&s, &p)).buttons, Button::B as u32);
    s.mapping_layouts.push(settings::MappingLayout {
        title: swap.clone(),
        mapping: [("13".into(), "1".into())].into(),
    });
    p.mapping_layout_title = swap;
    assert_eq!(
        controller(&mut d.session(&s, &p)).buttons,
        Button::Lb as u32
    );
}

#[test]
fn raw_chords_do_not_cross_players_and_quit_wins() {
    use Button::*;
    let d = Fake::default();
    let mut input = d.session(&Settings::default(), &Profile::default());
    d.players(&[[Back].into(), [Start].into()]);
    assert!(input.sample(0).pressed.has(Start));
    assert!(!input.sample(2).overlay);
    d.players(&[[Back, Start].into()]);
    assert!(!input.sample(3).overlay);
    assert!(forward(&mut input, 0)
        .0
        .iter()
        .all(|i| matches!(i,Input::Controller(c) if c.buttons==0)));
    assert!(input.sample(4).overlay);
    assert!(!input.sample(5).overlay);
    d.players(&[[Back].into()]);
    input.sample(6);
    assert!(forward(&mut input, 0).0.is_empty());
    d.players(&[[Back, Start, Lb, Rb].into()]);
    input.sample(7);
    let c = input.sample(8);
    assert!(c.quit && !c.overlay && !c.mouse);
}

#[test]
fn cleared_and_malformed_bindings_never_shorten_and_hold_resets_on_replacement() {
    let d = Fake::default();
    let mut s = Settings::default();
    s.global.overlay_buttons = Some(vec![]);
    s.global.mouse_input_buttons = vec![1, 15];
    s.global.mouse_input_hold_time = 1;
    let mut input = d.session(&s, &s.stream);
    d.players(&[[Button::Back, Button::Start].into()]);
    input.sample(0);
    assert!(!input.sample(1).overlay);
    d.players(&[[Button::Lb, Button::Rb].into()]);
    input.sample(2);
    d.0.borrow_mut().pads[0].device = 9;
    assert!(!input.sample(1002).mouse);
    assert!(!input.sample(2001).mouse);
    assert!(input.sample(2002).mouse);
    input.set_chords(&[], &[1, -1], 0);
    input.sample(2003);
    assert!(!input.sample(2004).mouse);
}

#[test]
fn natural_pan_sends_the_first_motion_above_six_pixels() {
    // Repeated coordinates can be skipped by the HID adapter. Even a small
    // slide must move the host cursor at the first threshold crossing.
    let d = Fake::default();
    let p = Profile {
        pointer_mode: settings::PointerMode::NaturalTrackpad,
        ..Default::default()
    };
    let mut input = d.session(&Settings::default(), &p);
    let mut step = |now, points: &[[u32; 2]]| {
        d.touch(points);
        input.sample(now);
        forward(&mut input, 0).0
    };
    assert!(step(0, &[[100, 360]]).is_empty());
    assert_eq!(step(1, &[[107, 360]]), [Input::MouseMove(6, 0)]);
    assert!(step(2, &[[107, 360]]).is_empty());
    // A three-pixel reversal at the default 0.993x speed truncates to -2.
    assert_eq!(step(3, &[[104, 360]]), [Input::MouseMove(-2, 0)]);
    assert!(step(4, &[]).is_empty());
}

#[test]
fn natural_pan_keeps_tap_tolerance_and_explicit_thresholds() {
    use settings::PointerMode::{GamingTrackpad, NaturalTrackpad};
    for (mode, threshold, pixels) in [
        (NaturalTrackpad, 8., 6),
        (NaturalTrackpad, 12., 11),
        (GamingTrackpad, 8., 7),
    ] {
        let d = Fake::default();
        let mut s = Settings::default();
        s.pointer.drag_threshold = threshold;
        let p = Profile {
            pointer_mode: mode,
            ..Default::default()
        };
        let mut input = d.session(&s, &p);
        let mut sent = vec![];
        for points in [&[[320, 360]][..], &[[320, 360 + pixels]], &[]] {
            d.touch(points);
            input.sample(0);
            sent.extend(forward(&mut input, 0).0);
        }
        if mode == NaturalTrackpad {
            assert_eq!(sent.len(), 1);
            input.sample(124);
            sent.extend(forward_at(&mut input, 0, 124).0);
        }
        assert!(matches!(
            sent.as_slice(),
            [
                Input::MouseButton { pressed: true, .. },
                Input::MouseButton { pressed: false, .. },
            ]
        ));
    }
}

#[test]
fn short_trackpad_pans_neither_click_nor_arm_a_drag() {
    use settings::{PointerMode::*, ScaleMode::*};
    for pointer_mode in [NaturalTrackpad, GamingTrackpad] {
        for scale_mode in [Fit, Fill, Stretch] {
            for (rotation, delta) in [
                (0, [20, 0]),
                (90, [0, -20]),
                (180, [-20, 0]),
                (270, [0, 20]),
            ] {
                let d = Fake::default();
                let mut s = Settings::default();
                s.display_rotation = rotation;
                let profile = Profile {
                    pointer_mode,
                    scale_mode,
                    mouse_speed_multiplier: 100,
                    ..Default::default()
                };
                let mut input = d.session(&s, &profile);
                let mut sent = vec![];
                // Each motion crosses the threshold in a single sample, yet
                // fits inside the tap recognizer's old 15 px tolerance.
                for now in 0..2 {
                    for points in [&[[320, 360]][..], &[[330, 360]], &[]] {
                        d.touch(points);
                        input.sample(now);
                        sent.extend(forward(&mut input, 0).0);
                    }
                }
                assert_eq!(
                    sent,
                    [
                        Input::MouseMove(delta[0], delta[1]),
                        Input::MouseMove(delta[0], delta[1])
                    ],
                    "{pointer_mode:?} {scale_mode:?} {rotation}"
                );
            }
        }
    }
}

#[test]
fn fit_bars_rotation_and_unsupported_touch_use_the_video_plan() {
    let d = Fake::default();
    let p = Profile {
        scale_mode: settings::ScaleMode::Fit,
        pointer_mode: settings::PointerMode::Multitouch,
        ..Default::default()
    };
    let mut input = d.session(&Settings::default(), &p);
    d.touch(&[[20, 300]]);
    input.sample(0);
    assert!(forward(&mut input, PEN_TOUCH_EVENTS).0.is_empty());
    d.touch(&[]);
    input.sample(1);
    forward(&mut input, PEN_TOUCH_EVENTS);
    d.touch(&[[160, 360]]);
    input.sample(2);
    assert!(
        matches!(forward(&mut input,PEN_TOUCH_EVENTS).0.as_slice(),[Input::Touch{phase:TouchPhase::Down,contact,..}] if [contact.x,contact.y]==[0.,0.5])
    );
    input.set_view(ZoomPan::default(), Rotation::Deg180);
    d.touch(&[]);
    input.sample(3);
    assert!(matches!(
        forward(&mut input, 0).0[0],
        Input::Touch {
            phase: TouchPhase::Cancel,
            ..
        }
    ));
    d.touch(&[[160, 360]]);
    input.sample(4);
    assert_eq!(
        forward(&mut input, 0).0[0],
        Input::MousePosition {
            x: 1280,
            y: 360,
            width: 1280,
            height: 720
        }
    );
}

fn touch_packets(
    s: &Settings,
    p: &Profile,
    point: [u32; 2],
    features: u32,
    frame: Size,
    screen: Size,
) -> Vec<Input> {
    let d = Fake::default();
    let mut input = d.session(s, p);
    d.touch(&[point]);
    input.sample(0);
    let mut sent = vec![];
    assert!(input.submit(
        0,
        features,
        frame,
        screen,
        |packet| {
            sent.push(packet);
            true
        },
        |_| panic!()
    ));
    sent
}

#[test]
fn input_only_has_no_video_bars_or_crop_even_with_saved_zoom() {
    use settings::ScaleMode::*;
    for scale_mode in [Fit, Fill, Stretch] {
        let p = Profile {
            scale_mode,
            pointer_mode: settings::PointerMode::Multitouch,
            remember_zoom_pan: true,
            ..Default::default()
        };
        for (rotation, origin, point) in [
            (0, [0., 0.], [0.125, 0.25]),
            (90, [0., 1.], [0.25, 0.875]),
            (180, [1., 1.], [0.875, 0.75]),
            (270, [1., 0.], [0.75, 0.125]),
        ] {
            let mut s = Settings::default();
            s.display_rotation = rotation;
            s.zoom_pan.zoom = 2.;
            for screen in [SCREEN, Size::new(1920, 1080)] {
                let width = screen.width as i16;
                let height = screen.height as i16;
                for (raw, expected) in [
                    ([0, 0], origin),
                    ([160, 180], point),
                    ([1280, 720], origin.map(|v| 1. - v)),
                ] {
                    let packets =
                        |features| touch_packets(&s, &p, raw, features, Size::default(), screen);
                    let sent = packets(PEN_TOUCH_EVENTS);
                    assert!(
                        matches!(sent.as_slice(), [Input::Touch { phase: TouchPhase::Down, contact, .. }]
                        if [contact.x,contact.y] == expected),
                        "{scale_mode:?} {rotation} {screen:?}: {sent:?}"
                    );
                    // A host without native touch expects local reference
                    // dimensions. Rotation is already in the normalized point.
                    assert_eq!(
                        packets(0)[0],
                        Input::MousePosition {
                            x: (expected[0] * width as f32) as i16,
                            y: (expected[1] * height as f32) as i16,
                            width,
                            height
                        }
                    );
                }
            }
        }
    }
}

#[test]
fn video_touches_still_obey_fit_bars_fill_crop_and_stretch() {
    use settings::ScaleMode::*;
    // At (1/4, 1/4) of a 16:9 output with a 4:3 stream.
    // Quarter-turn Fit puts this point in a bar. Fill crops the long axis.
    for (rotation, scale_mode, expected) in [
        (0, Fit, Some([1. / 6., 0.25])),
        (0, Fill, Some([0.25, 0.3125])),
        (0, Stretch, Some([0.25, 0.25])),
        (90, Fit, None),
        (90, Fill, Some([101. / 256., 0.75])),
        (90, Stretch, Some([0.25, 0.75])),
    ] {
        let mut s = Settings::default();
        s.display_rotation = rotation;
        let p = Profile {
            scale_mode,
            pointer_mode: settings::PointerMode::Multitouch,
            ..Default::default()
        };
        for screen in [SCREEN, Size::new(1920, 1080)] {
            for frame in [Size::new(960, 720), Size::new(1920, 1440)] {
                let sent = touch_packets(&s, &p, [320, 180], PEN_TOUCH_EVENTS, frame, screen);
                let actual = match sent.as_slice() {
                    [] => None,
                    [Input::Touch {
                        phase: TouchPhase::Down,
                        contact,
                        ..
                    }] => Some([contact.x, contact.y]),
                    _ => panic!("{sent:?}"),
                };
                assert_eq!(
                    actual, expected,
                    "{rotation} {scale_mode:?} {frame:?} {screen:?}"
                );
            }
        }
    }
}

#[test]
fn pinch_preserves_anchor_and_updates_renderer_transform() {
    let d = Fake::default();
    let p = Profile {
        scale_mode: settings::ScaleMode::Fit,
        ..Default::default()
    };
    let mut input = d.session(&Settings::default(), &p);
    input.pinch = true;
    d.touch(&[[280, 360], [520, 360]]);
    input.sample(0);
    forward(&mut input, 0);
    d.touch(&[[200, 360], [680, 360]]);
    input.sample(1);
    let (sent, local) = forward(&mut input, 0);
    assert!(sent.is_empty());
    assert!(matches!(local.as_slice(), [LocalEvent::Pinch { .. }]));
    assert_eq!(input.transform.zoom, 2.);
    let plan = PresentationPlan::new(
        Size::new(960, 720),
        SCREEN,
        input.mode,
        input.transform,
        false,
    );
    let mapped = plan.local_to_stream([440. / 1280., 0.5]).unwrap();
    assert!((mapped[0] - 0.25).abs() < 0.00001);
}

#[test]
fn effective_profile_clamps_pointer_settings_and_updates_controls() {
    let mut s = Settings::default();
    s.pointer.sensitivity_x = 12.;
    s.pointer.tap_to_click = false;
    s.global.disable_overlay_swipe = true;
    s.zoom_pan.zoom = 2.;
    let mut p = Profile {
        remember_zoom_pan: true,
        keyboard_fingers: -1,
        swap_mouse_keys: true,
        forward_motion: false,
        rumble_force: 0.5,
        ..Default::default()
    };
    let d = Fake::default();
    let mut input = d.session(&s, &p);
    assert_eq!(input.touch.pointer.sensitivity, [5., 1.]);
    assert!(!input.touch.pointer.tap_to_click && !input.touch.overlay_swipe);
    assert!(input.touch.mouse.swap_buttons);
    assert_eq!(input.touch.keyboard_fingers, None);
    assert!(!input.pads.input.controllers.motion.enabled);
    assert_eq!(input.transform.zoom, 2.);
    d.players(&[Buttons::default()]);
    controller(&mut input);
    assert!(input.feedback(
        Event::Rumble {
            controller: 0,
            low: 80,
            high: 60
        },
        1
    ));
    assert_eq!(d.0.borrow().motors[0].main, [40, 30]);
    p.keyboard_fingers = 2;
    input.update_profile(&p);
    d.touch(&[[100, 200], [200, 200]]);
    input.sample(2);
    assert_eq!(
        forward(&mut input, 0).1,
        [LocalEvent::Gesture(Gesture::ShowKeyboard)]
    );
    assert_eq!(input.transform.zoom, 2.);
}

#[test]
fn overlay_keys_poll_and_failed_pause_retries_before_gameplay() {
    let d = Fake::default();
    let mut input = d.session(&Settings::default(), &Profile::default());
    assert!(input.screen_keys(&[0x41], |_| true));
    assert!(!input.pause(|_| false));
    let sent = forward(&mut input, 0).0;
    assert_eq!(
        sent,
        [Input::Key {
            code: 65,
            pressed: false,
            modifiers: 0
        }]
    );
    input.keyboard().overlay_key(0x20, 20, |_| true).unwrap();
    let mut sent = vec![];
    assert!(input.poll_keys(120, |i| {
        sent.push(i);
        true
    }));
    assert_eq!(
        sent,
        [Input::Key {
            code: 32,
            pressed: false,
            modifiers: 0
        }]
    );
    assert!(input.disconnect(|_| true));
}

#[test]
fn unchanged_live_controls_keep_touch_but_docking_cancels_it() {
    let d = Fake::default();
    d.touch(&[[640, 360]]);
    let p = Profile {
        pointer_mode: settings::PointerMode::Multitouch,
        ..Default::default()
    };
    let mut input = d.session(&Settings::default(), &p);
    input.sample(0);
    forward(&mut input, PEN_TOUCH_EVENTS);
    input.update_profile(&p);
    input.set_chords(&[], &[], 0);
    input.set_view(ZoomPan::default(), Rotation::default());
    input.sample(1);
    assert!(forward(&mut input, PEN_TOUCH_EVENTS).0.is_empty());
    let mut sent = vec![];
    input.sample(2);
    assert!(input.submit(
        2,
        PEN_TOUCH_EVENTS,
        Size::new(960, 720),
        Size::new(1920, 1080),
        |i| {
            sent.push(i);
            true
        },
        |_| {}
    ));
    assert!(matches!(
        sent.as_slice(),
        [Input::Touch {
            phase: TouchPhase::Cancel,
            ..
        }]
    ));
}

#[test]
fn live_solo_joycon_toggle_retries_neutral_before_replacing_directions() {
    let d = Fake::default();
    d.players(&[[Button::Lb].into()]);
    {
        let mut devices = d.0.borrow_mut();
        devices.pads[0].single_joycon = true;
        devices.pads[0].pad.left = [-0.8, 0.7];
    }
    let mut p = Profile {
        swap_stick_to_dpad: true,
        ..Default::default()
    };
    let mut input = d.session(&Settings::default(), &p);
    let first = controller(&mut input);
    let expected = Button::Lb as u32 | Button::Down as u32 | Button::Left as u32;
    assert_eq!(first.buttons, expected);
    assert_eq!(first.left, [0, 0]);
    let diagnostic = input.sample_diagnostics(0).unwrap().state;
    assert_eq!(diagnostic.flags as u32, expected);
    assert_eq!(diagnostic.left, first.left);
    input.update_profile(&p);
    assert!(forward(&mut input, 0).0.is_empty());

    p.swap_stick_to_dpad = false;
    input.update_profile(&p);
    input.sample(2);
    assert!(!input.flush_release(|_| false));
    let packets = forward(&mut input, 0).0;
    assert!(
        matches!(packets.as_slice(), [Input::Controller(neutral), Input::Controller(analog)]
        if neutral.buttons == 0 && neutral.left == [0,0] &&
            analog.buttons == Button::Lb as u32 && analog.left[0] < 0 && analog.left[1] < 0)
    );
    p.swap_stick_to_dpad = true;
    input.update_profile(&p);
    input.sample(3);
    let packets = forward(&mut input, 0).0;
    assert!(
        matches!(packets.as_slice(), [Input::Controller(neutral), Input::Controller(digital)]
        if neutral.left == [0,0] && neutral.buttons == 0 &&
            digital.buttons == expected && digital.left == [0,0])
    );
}

#[test]
fn solo_toggle_leaves_full_layout_and_handheld_sessions_untouched() {
    for handheld in [true, false] {
        let d = Fake::default();
        d.players(&[[Button::Right].into()]);
        {
            let mut devices = d.0.borrow_mut();
            devices.pads[0].handheld = handheld;
            devices.pads[0].pad.left = [1., 0.];
            devices.pads[0].pad.right = [0., 1.];
        }
        let mut p = Profile {
            swap_stick_to_dpad: true,
            ..Default::default()
        };
        let mut input = d.session(&Settings::default(), &p);
        let c = controller(&mut input);
        assert_eq!(c.buttons, Button::Right as u32);
        assert!(c.left[0] > 0 && c.right[1] < 0);
        p.swap_stick_to_dpad = false;
        input.update_profile(&p);
        input.sample(2);
        assert!(forward(&mut input, 0).0.is_empty());
    }
}

#[test]
fn usb_escape_opens_once_after_two_seconds() {
    let d = Fake::default();
    let mut input = d.session(&Settings::default(), &Profile::default());
    d.0.borrow_mut().raw.key_count = 1;
    d.0.borrow_mut().raw.keys[0].bits[0] = 1 << 41;
    input.sample(1);
    assert!(!input.sample(2000).overlay);
    assert!(input.sample(2001).overlay);
    assert!(!input.sample(2002).overlay);
    assert!(input.blocked);
    d.0.borrow_mut().raw.key_count = 2;
    d.0.borrow_mut().raw.keys.swap(0, 1);
    assert!(!input.sample(2003).overlay);
    assert!(!input.blocked);
    d.0.borrow_mut().raw.keys[0].bits[0] = 1 << 41;
    assert!(!input.sample(4002).overlay);
    assert!(input.sample(4003).overlay);
}

#[test]
fn host_taps_follow_control_liveness_with_an_unchanged_video_viewport() {
    let d = Fake::default();
    let p = Profile {
        pointer_mode: settings::PointerMode::Multitouch,
        ..Default::default()
    };
    let mut input = d.session(&Settings::default(), &p);
    let silent = Arc::new(AtomicBool::new(false));
    input.watch_link(silent.clone());
    let mut sample = |ms, points: &[[u32; 2]]| {
        d.touch(points);
        input.sample(ms);
        forward_at(&mut input, PEN_TOUCH_EVENTS, ms)
            .0
            .into_iter()
            .filter_map(|packet| match packet {
                Input::Touch { phase, .. } => Some(phase),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let finger = &[[640, 360]];
    sample(0, &[]);
    assert_eq!(sample(800, finger), [TouchPhase::Down]);
    assert_eq!(sample(850, &[]), [TouchPhase::Up]);
    silent.store(true, Ordering::Relaxed);
    sample(1000, &[]);
    assert!(sample(1100, finger).is_empty());
    assert!(sample(1150, &[]).is_empty());
    silent.store(false, Ordering::Relaxed);
    assert!(sample(1200, &[]).is_empty());
    assert_eq!(sample(1300, finger), [TouchPhase::Down]);
    assert_eq!(sample(1350, &[]), [TouchPhase::Up]);
}

#[test]
fn a_silent_host_gets_one_release_and_then_only_the_current_state() {
    let d = Fake::default();
    d.players(&[[Button::A].into()]);
    let mut input = d.session(&Settings::default(), &Profile::default());
    let silent = Arc::new(AtomicBool::new(false));
    input.watch_link(silent.clone());
    assert_ne!(controller(&mut input).buttons, 0);

    silent.store(true, Ordering::Relaxed);
    assert_eq!(controller(&mut input).buttons, 0);
    // Nothing piles up behind the release, whatever is pressed meanwhile.
    d.players(&[[Button::B].into()]);
    input.sample(2);
    assert!(forward(&mut input, 0).0.is_empty());
    d.players(&[[Button::X].into()]);
    input.sample(3);
    assert!(forward(&mut input, 0).0.is_empty());

    silent.store(false, Ordering::Relaxed);
    let now = controller(&mut input).buttons;
    d.players(&[[Button::X].into()]);
    let fresh = controller(&mut d.session(&Settings::default(), &Profile::default())).buttons;
    assert_eq!(now, fresh);
}
