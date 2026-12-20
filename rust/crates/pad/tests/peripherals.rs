use artemis_input::{Button, Gesture, Motors, PointerMode, TouchProfile, MAX_CONTROLLERS};
use artemis_pad::{
    usb_to_vk, Backend, Finger, FrameOptions, Keys, LocalEvent, Pads, Peripherals, Sample,
};
use artemis_stream::{Input, TouchPhase};

#[derive(Default)]
struct Fake {
    pad: Option<Sample>,
    frame: Peripherals,
}
impl Backend for Fake {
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
    let mut sent = vec![];
    let mut local = vec![];
    assert!(p.submit_frame(
        10,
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
            Input::MouseMove(0, 9),
            Input::Scroll(-120)
        ]
    );
    p.peripherals = Peripherals::default();
    touch(&mut p, &[finger(0, 610, 310)]);
    assert_eq!(submit(&mut p, &opts).0, [mouse(2, false), mouse(3, false)]);
    touch(&mut p, &[]);
    assert_eq!(submit(&mut p, &opts).0, [mouse(1, true), mouse(1, false)]);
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
