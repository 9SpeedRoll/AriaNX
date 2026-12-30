use artemis_input::{Button, Gesture, Motors, PointerMode, TouchProfile, MAX_CONTROLLERS};
use artemis_pad::{
    usb_to_vk, Backend, Finger, FrameOptions, Keys, LocalEvent, Pads, Peripherals, Sample,
    TouchSnapshot,
};
use artemis_stream::{Input, TouchPhase};

#[derive(Default)]
struct Fake {
    pad: Option<Sample>,
    earlier: Option<artemis_input::Pad>,
    frame: Peripherals,
    history: Vec<TouchSnapshot>,
}
impl Backend for Fake {
    fn previous_pad(&self, _: u32, index: u32) -> Option<artemis_input::Pad> {
        self.earlier.filter(|_| index == 0)
    }
    fn sample(&mut self, out: &mut [Sample; MAX_CONTROLLERS]) -> usize {
        if let Some(p) = self.pad {
            out[0] = p;
            1
        } else {
            0
        }
    }
    fn peripherals(&mut self) -> Peripherals {
        self.frame
    }
    fn previous_touch(&self, index: u32) -> Option<TouchSnapshot> {
        self.history.get(index as usize).copied()
    }
    fn rumble(&mut self, _: u32, _: Motors) -> bool {
        true
    }
    fn suspend(&mut self) -> bool {
        true
    }
}

fn finger(id: u32, x: u32, y: u32) -> Finger {
    Finger { id, x, y }
}
fn touch(p: &mut Pads<Fake>, fingers: &[Finger]) {
    p.peripherals.touch_count = fingers.len() as u32;
    p.peripherals.touches[..fingers.len()].copy_from_slice(fingers);
}
fn submit(p: &mut Pads<Fake>, opts: &FrameOptions) -> (Vec<Input>, Vec<LocalEvent>) {
    submit_at(p, opts, 10)
}
fn submit_at(p: &mut Pads<Fake>, opts: &FrameOptions, now: u64) -> (Vec<Input>, Vec<LocalEvent>) {
    let mut sent = vec![];
    let mut local = vec![];
    assert!(p.submit_frame(
        now,
        opts,
        |packet| {
            sent.push(packet);
            true
        },
        |e| local.push(e)
    ));
    (sent, local)
}
fn native() -> FrameOptions<'static> {
    let mut o = FrameOptions::default();
    o.touch.pointer.mode = PointerMode::MultiTouch;
    o
}
fn key(code: u16, pressed: bool, modifiers: u8) -> Input {
    Input::Key {
        code,
        pressed,
        modifiers,
    }
}
fn mouse(button: u8, pressed: bool) -> Input {
    Input::MouseButton { button, pressed }
}

#[test]
fn expire_shortcut_before_usb_key_down() {
    let mut p = Pads::new(Fake::default());
    p.input
        .keyboard
        .shortcut(&[0x11, 0x43], 0, |_| true)
        .unwrap();
    p.peripherals.key_count = 1;
    p.peripherals.keys[0].bits[0] = 1 << 4;
    let mut sent = vec![];
    assert!(p.submit_frame(
        51,
        &native(),
        |packet| {
            sent.push(packet);
            true
        },
        |_| {}
    ));
    assert_eq!(
        sent,
        [key(0x43, false, 0), key(0x11, false, 0), key(65, true, 0)]
    );
}

#[test]
fn failed_pause_retries_all_device_releases_before_resuming() {
    let mut p = Pads::new(Fake::default());
    p.peripherals.key_count = 1;
    p.peripherals.keys[0].bits[0] = 1 << 4;
    p.peripherals.buttons = 1;
    touch(&mut p, &[finger(3, 400, 200)]);
    submit(&mut p, &native());
    assert!(!p.pause(|_| false));
    p.peripherals = Peripherals::default();
    let sent = submit(&mut p, &native()).0;
    assert!(matches!(
        sent[0],
        Input::Touch {
            pointer: 3,
            phase: TouchPhase::Cancel,
            ..
        }
    ));
    assert_eq!(&sent[1..], &[mouse(1, false), key(65, false, 0)]);
    assert!(submit(&mut p, &native()).0.is_empty());
}

#[test]
fn keyboard_history_preserves_taps_modifier_order_and_enter_ownership() {
    let mut backend = Fake::default();
    let state = &mut backend.frame;
    state.key_count = 3;
    state.keys[0].bits[3] = 1 << (228 - 192); // right ctrl
    state.keys[0].bits[0] = 1 << 4;
    state.keys[0].modifiers = 1;
    state.keys[1].bits[0] = 1 << 40;
    state.keys[1].bits[1] = 1 << (88 - 64);
    state.keys[2].bits[1] = 1 << (88 - 64);
    let mut p = Pads::new(backend);
    let mut sent = vec![];
    assert!(p.poll_frame(
        1,
        &native(),
        |i| {
            sent.push(i);
            true
        },
        |_| {}
    ));
    assert_eq!(
        sent,
        [
            key(0xa3, true, 2),
            key(65, true, 2),
            key(65, false, 2),
            key(0xa3, false, 0),
            key(13, true, 0)
        ]
    );
    p.peripherals = Peripherals::default();
    assert_eq!(submit(&mut p, &native()).0, [key(13, false, 0)]);
    assert_eq!(usb_to_vk(86), Some(0x6d));
    assert_eq!(usb_to_vk(115), Some(0x87));
    assert_eq!(usb_to_vk(255), None);
}

#[test]
fn keyboard_retries_without_unmodified_shortcut_or_stuck_shift() {
    let mut p = Pads::new(Fake::default());
    p.peripherals.key_count = 1;
    p.peripherals.keys[0] = Keys {
        bits: [1 << 5, 0, 0, 0],
        modifiers: 2,
    };
    let mut tried = vec![];
    assert!(!p.submit_frame(
        0,
        &native(),
        |i| {
            tried.push(i);
            false
        },
        |_| {}
    ));
    assert_eq!(tried, [key(0xa0, true, 1)]);
    assert_eq!(
        submit(&mut p, &native()).0,
        [key(0xa0, true, 1), key(66, true, 1)]
    );
    assert!(submit(&mut p, &native()).0.is_empty());
    p.peripherals.key_count = 0;
    assert!(!p.submit_frame(1, &native(), |_| false, |_| {}));
    assert_eq!(
        submit(&mut p, &native()).0,
        [key(66, false, 1), key(0xa0, false, 0)]
    );
}

fn history(snapshots: &[&[Finger]]) -> Pads<Fake> {
    let mut backend = Fake::default();
    for points in snapshots {
        let mut snapshot = TouchSnapshot {
            count: points.len() as u32,
            ..Default::default()
        };
        snapshot.touches[..points.len()].copy_from_slice(points);
        backend.history.push(snapshot);
    }
    Pads::new(backend)
}

#[test]
fn natural_pan_batches_history_with_the_current_sample_without_losing_subpixels() {
    let x = |v| finger(1, v, 360);
    let mut p = history(&[&[x(320)], &[x(328)], &[x(331)], &[x(339)]]);
    let opts = FrameOptions::default();
    p.sample();
    submit_at(&mut p, &opts, 0);
    p.sample();
    touch(&mut p, &[x(340)]);
    // Default 0.993x speed retains the 0.86 px fraction for the next poll.
    assert_eq!(submit_at(&mut p, &opts, 10).0, [Input::MouseMove(19, 0)]);
    touch(&mut p, &[x(341)]);
    assert_eq!(submit_at(&mut p, &opts, 11).0, [Input::MouseMove(1, 0)]);
    assert!(submit_at(&mut p, &opts, 12).0.is_empty());
}

#[test]
fn natural_pan_flushes_at_lift_before_tap_drag_and_scroll() {
    let x = |v| finger(1, v, 360);
    let b = finger(2, 400, 300);
    let mut p = history(&[
        &[x(320)],
        &[x(328)],
        &[x(330)],
        &[],
        &[x(330)],
        &[],
        &[x(340)],
        &[x(348)],
        &[x(352)],
        &[x(352), b],
        &[x(352), finger(2, 400, 360)],
    ]);
    let mut opts = FrameOptions::default();
    opts.touch.mouse.speed_percent = 100;
    p.sample();
    submit_at(&mut p, &opts, 0);
    p.sample();
    assert_eq!(
        submit_at(&mut p, &opts, 25).0,
        [
            Input::MouseMove(20, 0),
            mouse(1, true),
            mouse(1, false),
            Input::MouseMove(24, 0),
            Input::Scroll(-120)
        ]
    );
}

#[test]
fn rejected_natural_pan_batch_retries_once_even_on_an_idle_poll() {
    let x = |v| finger(1, v, 360);
    let mut p = history(&[&[x(320)], &[x(328)], &[x(334)]]);
    let opts = FrameOptions::default();
    p.sample();
    submit_at(&mut p, &opts, 0);
    p.sample();
    touch(&mut p, &[x(340)]);
    let mut rejected = vec![];
    assert!(!p.submit_frame(
        30,
        &opts,
        |e| {
            rejected.push(e);
            false
        },
        |_| panic!()
    ));
    assert_eq!(rejected, [Input::MouseMove(19, 0)]);
    assert_eq!(submit_at(&mut p, &opts, 31).0, rejected);
    assert!(submit_at(&mut p, &opts, 32).0.is_empty());
}

#[test]
fn natural_pan_flushes_before_a_held_drag_ends() {
    let x = |v| finger(1, v, 360);
    let mut p = history(&[&[x(329)], &[x(340)], &[]]);
    let mut opts = FrameOptions::default();
    opts.touch.mouse.speed_percent = 100;
    p.sample();
    touch(&mut p, &[x(320)]);
    submit_at(&mut p, &opts, 0);
    assert_eq!(submit_at(&mut p, &opts, 350).0, [mouse(1, true)]);
    p.sample();
    assert_eq!(
        submit_at(&mut p, &opts, 370).0,
        [Input::MouseMove(40, 0), mouse(1, false)]
    );
}

#[test]
fn rejected_natural_pan_never_replays_after_a_reserved_drag_release() {
    let x = |v| finger(1, v, 360);
    for lift_in_history in [false, true] {
        let mut p = if lift_in_history {
            history(&[&[x(329)], &[x(340)], &[]])
        } else {
            history(&[&[x(329)], &[x(340)]])
        };
        let mut opts = FrameOptions::default();
        opts.touch.mouse.speed_percent = 100;
        p.sample();
        touch(&mut p, &[x(320)]);
        submit_at(&mut p, &opts, 0);
        assert_eq!(submit_at(&mut p, &opts, 350).0, [mouse(1, true)]);
        p.sample();
        let mut attempts = vec![];
        assert!(!p.submit_frame(
            370,
            &opts,
            |e| {
                let reserved = e == mouse(1, false);
                attempts.push(e);
                reserved
            },
            |_| panic!()
        ));
        assert_eq!(attempts, [Input::MouseMove(40, 0), mouse(1, false)]);
        assert_eq!(submit_at(&mut p, &opts, 380).0, []);
        assert_eq!(submit_at(&mut p, &opts, 390).0, []);
    }
}

#[test]
fn rejected_natural_pan_keeps_moving_until_retry_or_release() {
    let x = |v| finger(1, v, 360);
    for release in [false, true] {
        let mut p = history(&[&[x(329)], &[x(340)]]);
        let mut opts = FrameOptions::default();
        opts.touch.mouse.speed_percent = 100;
        p.sample();
        touch(&mut p, &[x(320)]);
        submit_at(&mut p, &opts, 0);
        assert_eq!(submit_at(&mut p, &opts, 350).0, [mouse(1, true)]);
        p.sample();
        for (time, pos) in [(360, 342), (370, 346)] {
            touch(&mut p, &[x(pos)]);
            assert!(!p.submit_frame(time, &opts, |_| false, |_| panic!()));
        }
        if release {
            touch(&mut p, &[]);
            let mut accepted = vec![];
            assert!(!p.submit_frame(
                380,
                &opts,
                |e| {
                    if matches!(e, Input::MouseMove(..)) {
                        return false;
                    }
                    accepted.push(e);
                    true
                },
                |_| panic!()
            ));
            assert_eq!(accepted, [mouse(1, false)]);
        } else {
            assert_eq!(submit_at(&mut p, &opts, 380).0, [Input::MouseMove(52, 0)]);
        }
        assert_eq!(submit_at(&mut p, &opts, 390).0, []);
    }
}

#[test]
fn overflowing_natural_pan_owns_whole_pixels_even_when_its_flush_is_rejected() {
    let x = |v| finger(1, v, 360);
    for accepted in [true, false] {
        let mut p = history(&[&[x(100)], &[x(700)]]);
        let mut opts = FrameOptions::default();
        opts.touch.size = [3840, 2160];
        opts.touch.mouse.speed_percent = 100;
        opts.touch.pointer.sensitivity[0] = 5.0;
        p.sample();
        submit_at(&mut p, &opts, 0);
        p.sample();
        touch(&mut p, &[x(1200)]);
        let mut attempts = vec![];
        let ok = p.submit_frame(
            10,
            &opts,
            |e| {
                attempts.push(e);
                accepted
            },
            |_| panic!(),
        );
        assert_eq!(ok, accepted);
        if accepted {
            assert_eq!(
                attempts,
                [Input::MouseMove(18000, 0), Input::MouseMove(15000, 0)]
            );
        } else {
            assert_eq!(attempts, [Input::MouseMove(18000, 0)]);
            // The second packet is already accounted for in the bounded
            // retry. Mouse must not independently resubmit those 15000 px.
            assert_eq!(
                submit_at(&mut p, &opts, 11).0,
                [Input::MouseMove(i16::MAX, 0)]
            );
        }
        assert_eq!(submit_at(&mut p, &opts, 12).0, []);
    }
}

#[test]
fn natural_pan_obeys_overlay_and_physical_mouse_boundaries() {
    let x = |v| finger(1, v, 360);
    let mut opts = FrameOptions::default();
    opts.touch.mouse.speed_percent = 100;
    let mut p = history(&[&[x(70)], &[x(90)], &[x(95)], &[x(211)], &[x(240)]]);
    p.sample();
    submit_at(&mut p, &opts, 0);
    p.sample();
    let sent = std::cell::RefCell::new(vec![]);
    assert!(p.submit_frame(
        10,
        &opts,
        |e| {
            sent.borrow_mut().push(e);
            true
        },
        |local| {
            assert_eq!(local, LocalEvent::Gesture(Gesture::OpenOverlay));
            assert_eq!(sent.borrow().as_slice(), [Input::MouseMove(50, 0)]);
        }
    ));
    assert_eq!(
        sent.into_inner(),
        [Input::MouseMove(50, 0), Input::MouseMove(232, 0)]
    );

    let mut p = history(&[&[x(320)], &[x(330)], &[x(336)]]);
    p.sample();
    submit_at(&mut p, &opts, 0);
    p.sample();
    p.peripherals.movement = [0, 3];
    touch(&mut p, &[x(340)]);
    assert_eq!(
        submit_at(&mut p, &opts, 10).0,
        [
            Input::MouseMove(32, 0),
            Input::MouseMove(0, 6),
            Input::MouseMove(8, 0)
        ]
    );
}

#[test]
fn gaming_trackpad_keeps_each_pan_and_native_touch_sends_crossing_sample() {
    let x = |v| finger(1, v, 360);
    for mode in [PointerMode::TrackpadGaming, PointerMode::MultiTouch] {
        let mut opts = FrameOptions::default();
        opts.touch.pointer.mode = mode;
        opts.touch.mouse.speed_percent = 100;
        let mut p = history(&[&[x(320)], &[x(330)], &[x(340)], &[]]);
        p.sample();
        submit_at(&mut p, &opts, 0);
        p.sample();
        let sent = submit_at(&mut p, &opts, 10).0;
        if mode == PointerMode::TrackpadGaming {
            assert_eq!(sent, [Input::MouseMove(20, 0), Input::MouseMove(20, 0)]);
        } else {
            assert!(matches!(
                sent.as_slice(),
                [
                    Input::Touch {
                        phase: TouchPhase::Down,
                        ..
                    },
                    Input::Touch {
                        phase: TouchPhase::Move,
                        contact,
                        ..
                    },
                    Input::Touch {
                        phase: TouchPhase::Up,
                        ..
                    },
                ] if contact.x == 340. / 1280.
            ));
        }
    }
}

#[test]
fn brief_one_and_two_finger_taps_survive_without_repeating_other_inputs() {
    let a = finger(1, 600, 350);
    let b = finger(2, 720, 400);
    let mut p = history(&[&[a], &[a], &[], &[a, b], &[b]]);
    let opts = FrameOptions::default();
    p.sample();
    assert!(submit(&mut p, &opts).0.is_empty());
    p.sample();
    p.peripherals.key_count = 1;
    p.peripherals.keys[0].bits[0] = 1 << 4;
    p.peripherals.wheel = [0, 1];
    assert_eq!(
        submit(&mut p, &opts).0,
        [
            key(65, true, 0),
            mouse(1, true),
            mouse(1, false),
            mouse(3, true),
            mouse(3, false),
            Input::Scroll(120)
        ]
    );
    p.peripherals.wheel = [0, 0];
    assert!(submit(&mut p, &opts).0.is_empty());
    p.sample();
    p.discard_touch_history();
    assert_eq!(submit(&mut p, &opts).0, [key(65, false, 0)]);
}

#[test]
fn historical_lift_precedes_reused_native_id_and_latest_motion() {
    let a = finger(3, 240, 480);
    let b = finger(3, 360, 240);
    let mut p = history(&[&[a], &[], &[b]]);
    let opts = native();
    submit(&mut p, &opts);
    p.sample();
    touch(&mut p, &[a]);
    let sent = submit(&mut p, &opts).0;
    let phases: Vec<_> = sent
        .into_iter()
        .map(|packet| match packet {
            Input::Touch {
                pointer: 3, phase, ..
            } => phase,
            _ => panic!("unexpected packet"),
        })
        .collect();
    assert_eq!(
        phases,
        [
            TouchPhase::Down,
            TouchPhase::Up,
            TouchPhase::Down,
            TouchPhase::Move
        ]
    );
    touch(&mut p, &[]);
    assert!(matches!(
        submit(&mut p, &opts).0.as_slice(),
        [Input::Touch {
            phase: TouchPhase::Up,
            ..
        }]
    ));
}

#[test]
fn historical_up_retries_before_a_second_tap_on_the_same_native_id() {
    let a = finger(4, 450, 300);
    let mut p = history(&[&[a], &[], &[a]]);
    let opts = native();
    submit(&mut p, &opts);
    p.sample();
    let mut attempted = Vec::new();
    assert!(!p.submit_frame(
        10,
        &opts,
        |packet| {
            let Input::Touch {
                pointer: 4, phase, ..
            } = packet
            else {
                panic!("unexpected packet")
            };
            attempted.push(phase);
            attempted.len() != 2
        },
        |_| {}
    ));
    use TouchPhase::{Down, Up};
    assert_eq!(attempted, [Down, Up, Up, Down, Up]);
    assert_eq!(p.input.touch.count(), 0);
}

#[test]
fn historical_swipe_opens_overlay_instead_of_clicking_after_lift() {
    let mut p = history(&[
        &[finger(0, 40, 150)],
        &[finger(0, 300, 150)],
        &[],
        &[finger(1, 400, 120)],
    ]);
    let opts = FrameOptions::default();
    submit(&mut p, &opts);
    p.sample();
    let (sent, events) = submit(&mut p, &opts);
    assert_eq!(events, [LocalEvent::Gesture(Gesture::OpenOverlay)]);
    assert!(!sent.iter().any(|i| matches!(i, Input::MouseButton { .. })));
}

#[test]
fn historical_gesture_stops_before_following_tap_and_resume_skips_menu_history() {
    let a = finger(0, 600, 340);
    let mut p = history(&[&[a, finger(1, 640, 240), finger(2, 740, 300)], &[], &[a]]);
    let mut opts = FrameOptions::default();
    submit(&mut p, &opts);
    p.sample();
    let (sent, events) = submit(&mut p, &opts);
    assert_eq!(events, [LocalEvent::Gesture(Gesture::ShowKeyboard)]);
    assert!(sent.is_empty());
    assert!(p.pause(|_| true));
    p.sample();
    assert_eq!(submit(&mut p, &opts), (vec![], vec![]));
    opts.touch.keyboard_open = true;
    for _ in 0..2 {
        p.sample();
        assert_eq!(submit(&mut p, &opts), (vec![], vec![]));
    }
    p.sample();
    assert_eq!(submit(&mut p, &native()), (vec![], vec![]));
}

#[test]
fn historical_virtual_tap_pulses_controller_without_forwarding_contact() {
    let mut p = history(&[&[finger(1, 1170, 520)]]);
    let profile = TouchProfile::default();
    let opts = FrameOptions {
        profile: Some(&profile),
        ..native()
    };
    submit(&mut p, &opts);
    p.sample();
    assert!(
        matches!(submit(&mut p, &opts).0.as_slice(), [Input::Controller(press), Input::Controller(release)]
        if press.buttons == 0x1000 && release.buttons == 0)
    );
}

#[test]
fn mapped_touch_deduplicates_and_releases_before_finger_id_reuse() {
    let mut p = Pads::new(Fake::default());
    let mut opts = native();
    opts.map = &|[x, y]| (x >= 0.2).then_some([y, 1. - x]);
    let first = finger(5, 320, 360);
    touch(&mut p, &[first]);
    let down = submit(&mut p, &opts).0;
    assert!(
        matches!(down.as_slice(),[Input::Touch{pointer:5,phase:TouchPhase::Down,contact}] if [contact.x,contact.y]==[0.5,0.75])
    );
    assert!(submit(&mut p, &opts).0.is_empty());
    touch(&mut p, &[finger(5, 640, 360)]);
    assert!(matches!(
        submit(&mut p, &opts).0[0],
        Input::Touch {
            phase: TouchPhase::Move,
            ..
        }
    ));
    touch(&mut p, &[]);
    assert!(!p.submit_frame(2, &opts, |_| false, |_| {}));
    touch(&mut p, &[first]);
    let sent = submit(&mut p, &opts).0;
    assert!(matches!(
        sent[0],
        Input::Touch {
            phase: TouchPhase::Up,
            ..
        }
    ));
    assert_eq!(sent[1], down[0]);
    touch(&mut p, &[finger(5, 10, 20)]);
    assert!(matches!(
        submit(&mut p, &opts).0[0],
        Input::Touch {
            phase: TouchPhase::Cancel,
            ..
        }
    ));
}

#[test]
fn fallback_and_mode_change_do_not_reclick_held_touch() {
    let mut p = Pads::new(Fake::default());
    let mut opts = native();
    opts.touch.native_touch = false;
    touch(&mut p, &[finger(7, 640, 360)]);
    assert_eq!(
        submit(&mut p, &opts).0,
        [
            Input::MousePosition {
                x: 640,
                y: 360,
                width: 1280,
                height: 720
            },
            mouse(1, true)
        ]
    );
    opts.touch.pointer.mode = PointerMode::AbsoluteSwapped;
    assert_eq!(submit(&mut p, &opts).0, [mouse(1, false)]);
    touch(&mut p, &[]);
    submit(&mut p, &opts);
    touch(&mut p, &[finger(7, 640, 360)]);
    assert_eq!(submit(&mut p, &opts).0[1], mouse(3, true));
    let mut sent = vec![];
    assert!(p.disconnect(|i| {
        sent.push(i);
        true
    }));
    assert_eq!(sent, [mouse(3, false)]);
}

#[test]
fn local_pinch_cancels_native_touch_and_consumes_remaining_finger() {
    let mut p = Pads::new(Fake::default());
    let opts = FrameOptions {
        pinch: true,
        ..native()
    };
    let a = finger(2, 320, 360);
    touch(&mut p, &[a]);
    submit(&mut p, &opts);
    touch(&mut p, &[a, finger(3, 640, 360)]);
    assert!(matches!(
        submit(&mut p, &opts).0.as_slice(),
        [Input::Touch {
            pointer: 2,
            phase: TouchPhase::Cancel,
            ..
        }]
    ));
    touch(&mut p, &[finger(3, 960, 360), a]);
    assert_eq!(
        submit(&mut p, &opts),
        (
            vec![],
            vec![LocalEvent::Pinch {
                scale: 2.,
                previous: [0.375, 0.5],
                center: [0.5, 0.5]
            }]
        )
    );
    touch(&mut p, &[a]);
    assert_eq!(submit(&mut p, &opts), (vec![], vec![]));
    touch(&mut p, &[]);
    assert!(submit(&mut p, &opts).0.is_empty());
}

#[test]
fn interrupted_pinch_does_not_become_a_click_or_virtual_button() {
    let profile = TouchProfile::default();
    for (virtual_pad, native_touch) in [(false, true), (false, false), (true, true)] {
        let mut p = Pads::new(Fake::default());
        let mut opts = FrameOptions {
            profile: virtual_pad.then_some(&profile),
            pinch: true,
            ..native()
        };
        opts.touch.native_touch = native_touch;
        let a = finger(2, 520, 360);
        touch(&mut p, &[a, finger(3, 760, 360)]);
        submit(&mut p, &opts);
        // Lift just one finger and drag the other over the virtual A button.
        let held = finger(2, 1170, 520);
        touch(&mut p, &[held]);
        assert!(submit(&mut p, &opts).0.is_empty());
        assert!(p.pause(|_| true));
        assert!(submit(&mut p, &opts).0.is_empty());
        touch(&mut p, &[]);
        submit(&mut p, &opts);
        touch(&mut p, &[held]);
        let sent = submit(&mut p, &opts).0;
        if virtual_pad {
            assert!(matches!(sent.as_slice(), [Input::Controller(c)] if c.buttons == 0x1000));
        } else if !native_touch {
            assert_eq!(sent.last(), Some(&mouse(1, true)));
        } else {
            assert!(matches!(
                sent.as_slice(),
                [Input::Touch {
                    pointer: 2,
                    phase: TouchPhase::Down,
                    ..
                }]
            ));
        }
    }
}

#[test]
fn a_lift_seen_while_paused_allows_reuse_of_the_touch_id() {
    let mut p = Pads::new(Fake::default());
    let first = finger(0, 640, 360);
    touch(&mut p, &[first]);
    let down = submit(&mut p, &native()).0;
    assert!(!down.is_empty());
    assert!(p.pause(|_| true));
    // A modal view keeps sampling HID without submitting gameplay frames.
    p.sample();
    assert_eq!(p.peripherals.touch_count, 0);
    touch(&mut p, &[first]);
    assert_eq!(submit(&mut p, &native()).0, down);
}

#[test]
fn short_mouse_drag_and_release_keep_their_motion_and_wheel_order() {
    let mut p = Pads::new(Fake::default());
    let mut opts = native();
    opts.touch.mouse.speed_percent = 100;
    opts.touch.mouse.swap_buttons = true;
    p.peripherals.previous_count = 2;
    p.peripherals.previous[0].movement = [2, 0];
    p.peripherals.previous[1].buttons = 1;
    p.peripherals.previous[1].movement = [3, 0];
    p.peripherals.previous[1].wheel = [0, 1];
    p.peripherals.movement = [0, 4];
    assert_eq!(
        submit(&mut p, &opts).0,
        [
            Input::MouseMove(4, 0),
            mouse(3, true),
            Input::MouseMove(6, 0),
            Input::Scroll(120),
            mouse(3, false),
            Input::MouseMove(0, 8)
        ]
    );
    p.peripherals = Peripherals::default();
    assert!(submit(&mut p, &opts).0.is_empty());
}

#[test]
fn side_buttons_send_back_and_forward_and_release_on_pause() {
    let mut p = Pads::new(Fake::default());
    let mut opts = native();
    // Swapping left and right leaves the side buttons alone.
    opts.touch.mouse.swap_buttons = true;
    p.peripherals.previous_count = 1;
    p.peripherals.previous[0].buttons = 16; // libnx Back
    p.peripherals.buttons = 8; // libnx Forward
    assert_eq!(
        submit(&mut p, &opts).0,
        [mouse(4, true), mouse(4, false), mouse(5, true)]
    );
    p.peripherals.previous_count = 0;
    assert!(submit(&mut p, &opts).0.is_empty());
    let mut sent = Vec::new();
    assert!(p.pause(|packet| {
        sent.push(packet);
        true
    }));
    assert!(sent.contains(&mouse(5, false)));
}

#[test]
fn mouse_history_releases_on_menu_and_ignores_menu_clicks_on_resume() {
    let mut p = Pads::new(Fake::default());
    p.peripherals.previous_count = 1;
    p.peripherals.previous[0].buttons = 1;
    p.peripherals.buttons = 2;
    assert_eq!(
        submit(&mut p, &native()).0,
        [mouse(1, true), mouse(1, false), mouse(3, true)]
    );
    let mut sent = Vec::new();
    assert!(p.pause(|packet| {
        sent.push(packet);
        true
    }));
    assert_eq!(sent, [mouse(3, false)]);
    p.peripherals.buttons = 0;
    assert!(submit(&mut p, &native()).0.is_empty());
}

#[test]
fn stationary_touchpad_hold_grabs_once_and_drops_on_lift_or_pause() {
    let mut opts = FrameOptions::default();
    opts.touch.mouse.speed_percent = 100;
    for pause in [false, true] {
        let mut p = Pads::new(Fake::default());
        touch(&mut p, &[finger(1, 320, 360)]);
        for now in [100, 449] {
            assert!(submit_at(&mut p, &opts, now).0.is_empty());
        }
        assert_eq!(submit_at(&mut p, &opts, 450).0, [mouse(1, true)]);
        assert!(submit_at(&mut p, &opts, 900).0.is_empty());
        // No second deadzone after grabbing.
        touch(&mut p, &[finger(1, 322, 360)]);
        assert_eq!(submit_at(&mut p, &opts, 910).0, [Input::MouseMove(4, 0)]);
        if pause {
            let mut sent = vec![];
            assert!(p.pause(|e| {
                sent.push(e);
                true
            }));
            assert_eq!(sent, [mouse(1, false)]);
            assert!(submit_at(&mut p, &opts, 1500).0.is_empty());
        }
        touch(&mut p, &[]);
        let up = submit_at(&mut p, &opts, 1510).0;
        if pause {
            assert!(up.is_empty());
        } else {
            assert_eq!(up, [mouse(1, false)]);
        }
        assert!(submit_at(&mut p, &opts, 1520).0.is_empty());
    }
}

#[test]
fn touchpad_taps_click_immediately_but_a_following_slide_never_double_clicks() {
    let mut opts = FrameOptions::default();
    opts.touch.mouse.speed_percent = 100;
    let mut p = Pads::new(Fake::default());
    let mut step = |now, points: &[Finger]| {
        touch(&mut p, points);
        submit_at(&mut p, &opts, now).0
    };
    let a = finger(1, 320, 360);
    for start in [0, 100] {
        assert!(step(start, &[a]).is_empty());
        assert_eq!(step(start + 60, &[]), [mouse(1, true)]);
        assert!(step(start + 83, &[]).is_empty());
        assert_eq!(step(start + 84, &[]), [mouse(1, false)]);
        assert!(step(start + 85, &[]).is_empty());
    }
    // A second down on a title bar would maximize the window on COSMIC.
    assert!(step(1000, &[a]).is_empty());
    assert_eq!(step(1090, &[]), [mouse(1, true)]);
    assert_eq!(step(1100, &[a]), [mouse(1, false)]);
    assert!(step(1110, &[finger(1, 326, 360)]).is_empty());
    assert_eq!(
        step(1120, &[finger(1, 327, 360)]),
        [Input::MouseMove(14, 0)]
    );
    assert!(step(1600, &[finger(1, 327, 360)]).is_empty());
    assert!(step(1610, &[]).is_empty());
}

#[test]
fn touchpad_history_keeps_two_clicks_and_times_the_last_release_from_delivery() {
    let a = finger(1, 320, 360);
    let mut p = history(&[&[a], &[], &[a], &[]]);
    let opts = FrameOptions::default();
    p.sample();
    assert!(submit_at(&mut p, &opts, 0).0.is_empty());
    p.sample();
    assert_eq!(
        submit_at(&mut p, &opts, 150).0,
        [mouse(1, true), mouse(1, false), mouse(1, true)]
    );
    assert!(submit_at(&mut p, &opts, 173).0.is_empty());
    assert_eq!(submit_at(&mut p, &opts, 174).0, [mouse(1, false)]);
}

#[test]
fn touchpad_tap_retries_rejected_release_without_a_duplicate_press() {
    let mut p = Pads::new(Fake::default());
    let opts = FrameOptions::default();
    touch(&mut p, &[finger(1, 320, 360)]);
    assert!(submit_at(&mut p, &opts, 0).0.is_empty());
    touch(&mut p, &[]);
    assert_eq!(submit_at(&mut p, &opts, 30).0, [mouse(1, true)]);
    let mut failed = vec![];
    assert!(!p.submit_frame(
        54,
        &opts,
        |e| {
            failed.push(e);
            false
        },
        |_| panic!()
    ));
    assert_eq!(failed, [mouse(1, false)]);
    assert_eq!(submit_at(&mut p, &opts, 55).0, [mouse(1, false)]);
    assert!(submit_at(&mut p, &opts, 56).0.is_empty());
}

#[test]
fn touchpad_tap_times_from_retried_press_and_yields_to_a_physical_click() {
    let mut p = Pads::new(Fake::default());
    let opts = FrameOptions::default();
    touch(&mut p, &[finger(1, 320, 360)]);
    assert!(submit_at(&mut p, &opts, 0).0.is_empty());
    touch(&mut p, &[]);
    let mut failed = vec![];
    assert!(!p.submit_frame(
        30,
        &opts,
        |e| {
            failed.push(e);
            false
        },
        |_| panic!()
    ));
    assert_eq!(failed, [mouse(1, true)]);
    assert_eq!(submit_at(&mut p, &opts, 65).0, [mouse(1, true)]);
    assert!(submit_at(&mut p, &opts, 82).0.is_empty());
    p.peripherals.buttons = 1;
    assert_eq!(
        submit_at(&mut p, &opts, 83).0,
        [mouse(1, false), mouse(1, true)]
    );
    assert!(submit_at(&mut p, &opts, 100).0.is_empty());
    p.peripherals.buttons = 0;
    assert_eq!(submit_at(&mut p, &opts, 105).0, [mouse(1, false)]);
}

#[test]
fn a_held_virtual_button_does_not_shorten_a_touchpad_tap() {
    let profile = TouchProfile::default();
    let opts = FrameOptions {
        profile: Some(&profile),
        ..FrameOptions::default()
    };
    let mut p = Pads::new(Fake::default());
    let held = finger(1, 1170, 520);
    touch(&mut p, &[held, finger(2, 640, 360)]);
    submit_at(&mut p, &opts, 0);
    touch(&mut p, &[held]);
    assert_eq!(submit_at(&mut p, &opts, 30).0, [mouse(1, true)]);
    assert_eq!(submit_at(&mut p, &opts, 54).0, [mouse(1, false)]);
}

#[test]
fn pinch_consumes_new_contacts_but_still_releases_a_recent_touchpad_tap() {
    let mut p = Pads::new(Fake::default());
    let opts = FrameOptions {
        pinch: true,
        ..FrameOptions::default()
    };
    let a = finger(1, 320, 360);
    touch(&mut p, &[a]);
    assert!(submit_at(&mut p, &opts, 0).0.is_empty());
    touch(&mut p, &[]);
    assert_eq!(submit_at(&mut p, &opts, 30).0, [mouse(1, true)]);
    touch(&mut p, &[a, finger(2, 650, 360)]);
    assert_eq!(submit_at(&mut p, &opts, 31).0, [mouse(1, false)]);
    assert!(submit_at(&mut p, &opts, 60).0.is_empty());
}

#[test]
fn touchpad_tap_releases_on_pause_and_disconnect_even_before_deadline() {
    for disconnect in [false, true] {
        let mut p = Pads::new(Fake::default());
        let opts = FrameOptions::default();
        touch(&mut p, &[finger(1, 320, 360)]);
        assert!(submit_at(&mut p, &opts, 0).0.is_empty());
        touch(&mut p, &[]);
        assert_eq!(submit_at(&mut p, &opts, 30).0, [mouse(1, true)]);
        let mut sent = vec![];
        let collect = |e| {
            sent.push(e);
            true
        };
        assert!(if disconnect {
            p.disconnect(collect)
        } else {
            p.pause(collect)
        });
        assert_eq!(sent, [mouse(1, false)]);
        assert!(submit_at(&mut p, &opts, 60).0.is_empty());
    }
}

#[test]
fn touchpad_hold_does_not_override_other_modes_or_disabled_clicks() {
    for mode in [
        PointerMode::TrackpadGaming,
        PointerMode::MultiTouch,
        PointerMode::TrackpadNatural,
    ] {
        let mut opts = FrameOptions::default();
        opts.touch.pointer.mode = mode;
        opts.touch.pointer.tap_to_click = mode != PointerMode::TrackpadNatural;
        let mut p = Pads::new(Fake::default());
        touch(&mut p, &[finger(1, 320, 360)]);
        let down = submit_at(&mut p, &opts, 0).0;
        assert!(submit_at(&mut p, &opts, 500).0.is_empty());
        touch(&mut p, &[]);
        let up = submit_at(&mut p, &opts, 510).0;
        match mode {
            PointerMode::MultiTouch => {
                assert!(matches!(
                    down.as_slice(),
                    [Input::Touch {
                        phase: TouchPhase::Down,
                        ..
                    }]
                ));
                assert!(matches!(
                    up.as_slice(),
                    [Input::Touch {
                        phase: TouchPhase::Up,
                        ..
                    }]
                ));
            }
            PointerMode::TrackpadGaming => {
                assert!(down.is_empty());
                assert_eq!(up, [mouse(1, true), mouse(1, false)]);
            }
            _ => assert!(down.is_empty() && up.is_empty()),
        }
    }
}

#[test]
fn additional_fingers_preempt_the_touchpad_hold_without_a_left_click() {
    let mut p = Pads::new(Fake::default());
    let opts = FrameOptions::default();
    let mut step = |now, points: &[Finger]| {
        touch(&mut p, points);
        submit_at(&mut p, &opts, now)
    };
    let a = finger(1, 320, 360);
    let b = finger(2, 640, 360);
    assert!(step(0, &[a]).0.is_empty());
    assert!(step(350, &[a, b]).0.is_empty());
    assert_eq!(step(380, &[]).0, [mouse(3, true), mouse(3, false)]);
    assert!(step(400, &[a, b]).0.is_empty());
    assert_eq!(
        step(450, &[a, finger(2, 640, 420)]).0,
        [Input::Scroll(-120)]
    );
    assert!(step(900, &[a]).0.is_empty());
    assert!(step(950, &[]).0.is_empty());
    assert_eq!(
        step(1000, &[a, b, finger(3, 800, 360)]),
        (vec![], vec![LocalEvent::Gesture(Gesture::ShowKeyboard)])
    );
    assert!(step(1050, &[]).0.is_empty());
    assert!(step(1100, &[a]).0.is_empty());
    assert_eq!(step(1450, &[a]).0, [mouse(1, true)]);
    // A second finger during a drag drops it before any scroll.
    assert_eq!(step(1500, &[a, b]).0, [mouse(1, false)]);
    assert!(step(1510, &[]).0.is_empty());
}

#[test]
fn default_usb_motion_preserves_each_count_across_reversals_bursts_and_stalls() {
    let mut p = Pads::new(Fake::default());
    let opts = native();
    for (now, x, y) in [(0, 1, -1), (1, -1, 1), (1, 320, -160), (501, -1, 0)] {
        p.peripherals.movement = [x, y];
        assert_eq!(
            submit_at(&mut p, &opts, now).0,
            [Input::MouseMove(x as i16, y as i16)]
        );
    }
}

#[test]
fn fractional_motion_cannot_swallow_an_opposite_usb_count() {
    let mut p = Pads::new(Fake::default());
    let mut opts = native();
    opts.touch.mouse.speed_percent = 0;
    p.peripherals.movement = [5, -5];
    assert!(submit(&mut p, &opts).0.is_empty());
    p.peripherals.movement = [-1, 1];
    assert_eq!(submit(&mut p, &native()).0, [Input::MouseMove(-1, 1)]);
    p.peripherals.movement = [5, -5];
    assert_eq!(submit(&mut p, &opts).0, [Input::MouseMove(1, -1)]);
}

#[test]
fn rejected_usb_counts_retry_once_even_after_a_speed_change() {
    let mut p = Pads::new(Fake::default());
    let mut opts = native();
    p.peripherals.movement = [1, -1];
    assert!(!p.submit_frame(0, &opts, |_| false, |_| {}));
    p.peripherals.movement = [0, 0];
    opts.touch.mouse.speed_percent = 100;
    assert_eq!(submit_at(&mut p, &opts, 1).0, [Input::MouseMove(1, -1)]);
    assert!(submit_at(&mut p, &opts, 2).0.is_empty());
}

#[test]
fn wheel_speed_preserves_fractional_ticks_and_inversion() {
    let mut p = Pads::new(Fake::default());
    let mut opts = native();
    p.peripherals.wheel = [0, 1];
    assert_eq!(submit(&mut p, &opts).0, [Input::Scroll(120)]);
    opts.touch.mouse.wheel_percent = 50;
    assert_eq!(submit(&mut p, &opts).0, [Input::Scroll(60)]);
    opts.touch.mouse.wheel_percent = 60;
    assert_eq!(submit(&mut p, &opts).0, [Input::Scroll(72)]);
    opts.touch.mouse.invert_scroll = true;
    opts.touch.mouse.wheel_percent = 33;
    let total: i16 = (0..5)
        .map(|_| match submit(&mut p, &opts).0[..] {
            [Input::Scroll(n)] => n,
            ref other => panic!("unexpected events: {other:?}"),
        })
        .sum();
    assert_eq!(total, -198);
}

#[test]
fn physical_mouse_rotates_and_taps_still_work_in_trackpad_mode() {
    let mut p = Pads::new(Fake::default());
    let opts = FrameOptions {
        rotate: &|[x, y]| [-y, x],
        ..Default::default()
    };
    p.peripherals.buttons = 6;
    p.peripherals.movement = [10, 0];
    p.peripherals.wheel = [0, -1];
    assert_eq!(
        submit(&mut p, &opts).0,
        [
            mouse(2, true),
            mouse(3, true),
            Input::MouseMove(0, 10),
            Input::Scroll(-120)
        ]
    );
    p.peripherals = Peripherals::default();
    touch(&mut p, &[finger(0, 610, 310)]);
    assert_eq!(submit(&mut p, &opts).0, [mouse(2, false), mouse(3, false)]);
    touch(&mut p, &[]);
    assert_eq!(submit(&mut p, &opts).0, [mouse(1, true)]);
    p.peripherals.movement = [10, 0];
    assert_eq!(
        submit_at(&mut p, &opts, 11).0,
        [mouse(1, false), Input::MouseMove(0, 10)]
    );
}

#[test]
fn assist_preserves_a_trigger_tap_without_repeating_stick_scroll() {
    let mut p = Pads::new(Fake {
        pad: Some(Sample {
            device: 1,
            ..Default::default()
        }),
        earlier: Some(artemis_input::Pad {
            buttons: [Button::Rt].into(),
            left: [0., 1.],
            ..Default::default()
        }),
        ..Default::default()
    });
    let opts = FrameOptions::default();
    p.sample();
    touch(&mut p, &[finger(1, 600, 200)]);
    submit_at(&mut p, &opts, 10);
    p.sample();
    touch(&mut p, &[finger(1, 600, 200)]);
    let (sent, _) = submit_at(&mut p, &opts, 200);
    assert_eq!(sent, [mouse(1, true), mouse(1, false)]);
    assert!(submit_at(&mut p, &opts, 201).0.is_empty());
}

#[test]
fn gestures_stay_local_and_trackpad_assist_suppresses_primary_trigger() {
    let mut pad = Sample {
        device: 12,
        ..Default::default()
    };
    pad.pad.buttons = [Button::Rt].into();
    let mut p = Pads::new(Fake {
        pad: Some(pad),
        ..Default::default()
    });
    p.sample();
    let opts = FrameOptions::default();
    touch(&mut p, &[finger(1, 600, 200)]);
    let (sent, _) = submit(&mut p, &opts);
    assert_eq!(sent[0], mouse(1, true));
    assert!(matches!(sent[2],Input::Controller(c) if c.triggers==[0,0]));
    touch(
        &mut p,
        &[
            finger(1, 600, 200),
            finger(2, 650, 200),
            finger(3, 710, 200),
        ],
    );
    let (sent, local) = submit(&mut p, &opts);
    assert_eq!(sent[0], mouse(1, false));
    assert!(matches!(sent[1],Input::Controller(c) if c.triggers==[0,255]));
    assert_eq!(local, [LocalEvent::Gesture(Gesture::ShowKeyboard)]);
}

#[test]
fn virtual_only_pad_retries_rejected_release_and_disconnects() {
    let mut p = Pads::new(Fake::default());
    let profile = TouchProfile::default();
    let opts = FrameOptions {
        profile: Some(&profile),
        ..native()
    };
    touch(&mut p, &[finger(1, 1170, 520), finger(2, 300, 70)]);
    let sent = submit(&mut p, &opts).0;
    assert!(
        matches!(sent.as_slice(),[Input::ControllerArrival{active_mask:1,..},Input::Controller(c)] if c.buttons==0x1000 && c.triggers==[255,0])
    );
    assert!(p.samples().is_empty());
    touch(&mut p, &[]);
    assert!(!p.submit_frame(2, &opts, |_| false, |_| {}));
    assert!(
        matches!(submit(&mut p,&opts).0.as_slice(),[Input::Controller(c)] if c.active_mask==1 && c.buttons==0 && c.triggers==[0,0])
    );
    assert!(submit(&mut p, &opts).0.is_empty());
    let mut sent = vec![];
    assert!(p.disconnect(|i| {
        sent.push(i);
        true
    }));
    assert!(matches!(sent.as_slice(),[Input::Controller(c)] if c.active_mask==0));
}

#[test]
fn captured_stick_overrides_then_restores_physical_and_uncaptured_finger_is_forwarded() {
    let mut pad = Sample {
        device: 1,
        ..Default::default()
    };
    pad.pad.left = [-1., 0.];
    pad.pad.buttons = [Button::A].into();
    let mut p = Pads::new(Fake {
        pad: Some(pad),
        ..Default::default()
    });
    p.sample();
    let profile = TouchProfile::default();
    let opts = FrameOptions {
        profile: Some(&profile),
        ..native()
    };
    submit(&mut p, &opts);
    touch(&mut p, &[finger(0, 416, 587), finger(1, 640, 360)]);
    let sent = submit(&mut p, &opts).0;
    assert!(matches!(
        sent[0],
        Input::Touch {
            pointer: 1,
            phase: TouchPhase::Down,
            ..
        }
    ));
    assert!(matches!(sent[1],Input::Controller(c) if c.left[0]==0 && c.buttons==0x2000));
    touch(&mut p, &[finger(0, 920, 587), finger(1, 640, 360)]);
    assert!(matches!(submit(&mut p,&opts).0.as_slice(),[Input::Controller(c)] if c.left[0]==32767));
    touch(&mut p, &[finger(1, 640, 360)]);
    assert!(
        matches!(submit(&mut p,&opts).0.as_slice(),[Input::Controller(c)] if c.left[0]==-32767)
    );
}

#[test]
fn touchscreen_brush_preserves_down_and_up_at_the_origin() {
    for native_touch in [true, false] {
        for size in [[1280, 720], [1920, 1080]] {
            let mut opts = native();
            opts.touch.native_touch = native_touch;
            opts.touch.size = size;
            let mut p = Pads::new(Fake::default());
            touch(&mut p, &[finger(7, 640, 360)]);
            let down = submit_at(&mut p, &opts, 0).0;
            for dx in [1, 4, 8, 9, 12] {
                touch(&mut p, &[finger(7, 640 + dx, 360)]);
                assert!(submit_at(&mut p, &opts, dx as u64).0.is_empty());
            }
            touch(&mut p, &[]);
            let up = submit_at(&mut p, &opts, 13).0;
            if native_touch {
                assert!(
                    matches!(down.as_slice(), [Input::Touch{phase:TouchPhase::Down,contact,..}] if contact.x==0.5)
                );
                assert!(
                    matches!(up.as_slice(), [Input::Touch{phase:TouchPhase::Up,contact,..}] if contact.x==0.5)
                );
            } else {
                assert_eq!(down[1], mouse(1, true));
                assert_eq!(up[0], down[0]);
                assert_eq!(up[1], mouse(1, false));
            }
            // No timer. The very next sample can start a drag. Once moving,
            // a return inside the initial tolerance is still a real move.
            touch(&mut p, &[finger(7, 640, 360)]);
            assert_eq!(submit_at(&mut p, &opts, 14).0, down);
            for dy in [13, 1] {
                touch(&mut p, &[finger(7, 640, 360 + dy)]);
                let moved = submit_at(&mut p, &opts, 14).0;
                if native_touch {
                    assert!(
                        matches!(moved.as_slice(),[Input::Touch{phase:TouchPhase::Move,contact,..}] if contact.y==(360+dy) as f32/720.)
                    );
                } else {
                    assert!(
                        matches!(moved.as_slice(),[Input::MousePosition{y,..}] if *y>size[1]/2)
                    );
                }
            }
        }
    }
}
