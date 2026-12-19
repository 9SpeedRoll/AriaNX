use artemis_input::{
    Battery, Button, Event, Gesture, Motors, MouseButton, Pad, TouchPhase, MAX_CONTROLLERS,
};
use artemis_pad::{stream_input, Backend, MotionSample, Pads, Sample};
use artemis_stream::{self as stream, Controller, Event as Feedback, Input, Motion};
use std::{cell::RefCell, rc::Rc};

#[test]
fn host_packets_preserve_units_and_local_actions_stay_local() {
    assert_eq!(stream_input(Event::Scroll(-3)), Some(Input::Scroll(-360)));
    assert_eq!(
        stream_input(Event::HighResScroll {
            horizontal: true,
            delta: 7
        }),
        Some(Input::HorizontalScroll(7))
    );
    assert_eq!(
        stream_input(Event::HighResScroll {
            horizontal: false,
            delta: -1
        }),
        Some(Input::Scroll(-1))
    );
    assert_eq!(
        stream_input(Event::MouseButton {
            button: MouseButton::Right,
            pressed: false
        }),
        Some(Input::MouseButton {
            button: 3,
            pressed: false
        })
    );
    assert_eq!(
        stream_input(Event::MousePosition {
            position: [6, 7],
            size: [1280, 720]
        }),
        Some(Input::MousePosition {
            x: 6,
            y: 7,
            width: 1280,
            height: 720
        })
    );
    assert_eq!(
        stream_input(Event::MouseMove(-10, 9)),
        Some(Input::MouseMove(-10, 9))
    );
    assert_eq!(
        stream_input(Event::Key {
            code: 0x41,
            pressed: true,
            modifiers: 2
        }),
        Some(Input::Key {
            code: 0x41,
            pressed: true,
            modifiers: 2
        })
    );
    assert_eq!(
        stream_input(Event::Battery {
            slot: 2,
            reading: Battery::default()
        }),
        Some(Input::ControllerBattery {
            number: 2,
            state: 0,
            percent: None
        })
    );
    assert_eq!(stream_input(Event::Gesture(Gesture::OpenOverlay)), None);
    assert_eq!(
        stream_input(Event::Rumble {
            slot: 0,
            motors: Motors::default()
        }),
        None
    );
}

#[test]
fn touch_phase_conversion_uses_names_instead_of_ordinals() {
    for (phase, wire) in [
        (TouchPhase::Down, stream::TouchPhase::Down),
        (TouchPhase::Move, stream::TouchPhase::Move),
        (TouchPhase::Up, stream::TouchPhase::Up),
        (TouchPhase::Cancel, stream::TouchPhase::Cancel),
    ] {
        assert_eq!(
            stream_input(Event::Touch {
                id: 3,
                phase,
                position: [0.4, 0.8]
            }),
            Some(Input::Touch {
                phase: wire,
                pointer: 3,
                contact: stream::Contact {
                    x: 0.4,
                    y: 0.8,
                    ..Default::default()
                }
            })
        );
    }
}

#[derive(Default)]
struct Fake {
    frame: Vec<Sample>,
    rumble: Vec<(u32, Motors)>,
    suspended: usize,
    fail_stop: bool,
}

#[derive(Default, Clone)]
struct Device(Rc<RefCell<Fake>>);

impl Backend for Device {
    fn sample(&mut self, out: &mut [Sample; MAX_CONTROLLERS]) -> usize {
        let fake = self.0.borrow();
        out[..fake.frame.len()].copy_from_slice(&fake.frame);
        fake.frame.len()
    }
    fn rumble(&mut self, id: u32, motors: Motors) -> bool {
        let mut fake = self.0.borrow_mut();
        fake.rumble.push((id, motors));
        !(fake.fail_stop && motors == Motors::default())
    }
    fn suspend(&mut self) -> bool {
        self.0.borrow_mut().suspended += 1;
        true
    }
}

fn player(device: u32) -> Sample {
    Sample {
        device,
        pad: Pad {
            buttons: [Button::A, Button::Lt].into(),
            left: [1., 0.],
            ..Default::default()
        },
        battery: Battery::from_npad(2, false, false, true),
        motion: Some(MotionSample {
            acceleration: [1., 2., 3.],
            angular_velocity: [std::f32::consts::PI, 0., 0.],
        }),
        ..Default::default()
    }
}

fn frame(pads: &mut Pads<Device>, now: u64) -> Vec<Input> {
    let mut sent = vec![];
    assert!(pads.poll(now, false, |packet| {
        sent.push(packet);
        true
    }));
    sent
}

#[test]
fn sample_inspect_submit_and_deduplicate() {
    let device = Device::default();
    device.0.borrow_mut().frame = vec![player(1)];
    let mut pads = Pads::new(device);
    assert!(pads.sample()[0].pad.buttons.has(Button::A));
    let mut sent = vec![];
    assert!(pads.submit(0, false, |packet| {
        sent.push(packet);
        true
    }));
    assert_eq!(
        sent,
        [
            Input::ControllerArrival {
                number: 0,
                active_mask: 1,
                kind: 0,
                buttons: 0,
                capabilities: 0x72
            },
            Input::Controller(Controller {
                active_mask: 1,
                buttons: 0x2000,
                triggers: [255, 0],
                left: [32767, 0],
                ..Default::default()
            }),
            Input::ControllerBattery {
                number: 0,
                state: 2,
                percent: Some(50)
            }
        ]
    );
    assert!(frame(&mut pads, 1).is_empty());
    assert_eq!(frame(&mut pads, 30000), [sent[2]]);
    sent.clear();
    assert!(pads.poll(30001, true, |p| {
        sent.push(p);
        true
    }));
    assert_eq!(
        sent,
        [Input::Controller(Controller {
            active_mask: 1,
            buttons: 0x2000,
            ..Default::default()
        })]
    );
}

#[test]
fn motion_feedback_is_per_controller_and_sensor() {
    let device = Device::default();
    device.0.borrow_mut().frame = vec![player(1), player(2)];
    let mut pads = Pads::new(device);
    frame(&mut pads, 0);
    assert_eq!(
        pads.input.controllers.diagnostics(1).unwrap().gyroscope,
        [180., 0., 0.]
    );
    let rate = |hz| Feedback::MotionRate {
        controller: 1,
        kind: 2,
        hz,
    };
    assert!(pads.feedback(rate(50), 1., 1));
    let gyro = Input::ControllerMotion {
        number: 1,
        kind: Motion::Gyroscope,
        axes: [180., 0., 0.],
    };
    assert_eq!(frame(&mut pads, 2), [gyro]);
    assert!(frame(&mut pads, 21).is_empty());
    assert_eq!(frame(&mut pads, 22), [gyro]);
    assert!(pads.feedback(rate(0), 1., 23));
    assert!(frame(&mut pads, 42).is_empty());
    assert!(!pads.feedback(
        Feedback::MotionRate {
            controller: 5,
            kind: 1,
            hz: 50
        },
        1.,
        44
    ));
    assert!(!pads.feedback(Feedback::Started, 1., 44));
}

const RUMBLE: Feedback = Feedback::Rumble {
    controller: 0,
    low: 120,
    high: 80,
};

#[test]
fn replug_same_slot_waits_for_host_release_and_clears_motion_rate() {
    let device = Device::default();
    device.0.borrow_mut().frame = vec![player(0x101)];
    let mut pads = Pads::new(device.clone());
    frame(&mut pads, 0);
    assert!(pads.feedback(
        Feedback::MotionRate {
            controller: 0,
            kind: 1,
            hz: 100
        },
        1.,
        1
    ));
    assert!(matches!(
        frame(&mut pads, 2)[0],
        Input::ControllerMotion {
            kind: Motion::Accelerometer,
            ..
        }
    ));
    device.0.borrow_mut().frame = vec![player(0x201)];
    assert!(!pads.poll(3, false, |_| false));
    assert!(!pads.feedback(RUMBLE, 1., 4));
    let packets = frame(&mut pads, 15);
    assert_eq!(packets[0], Input::Controller(Controller::default()));
    assert!(matches!(
        packets[1],
        Input::ControllerArrival { number: 0, .. }
    ));
    assert!(!packets
        .iter()
        .any(|p| matches!(p, Input::ControllerMotion { .. })));
    assert!(pads.feedback(RUMBLE, 1., 16));
    assert_eq!(device.0.borrow().rumble[0].0, 0x201);
}

#[test]
fn player_reassignment_retries_failed_stop_before_rebinding() {
    let device = Device::default();
    device.0.borrow_mut().frame = vec![player(42), player(77)];
    let mut pads = Pads::new(device.clone());
    frame(&mut pads, 0);
    assert!(pads.feedback(RUMBLE, 0.5, 1));
    assert!(pads.feedback(
        Feedback::TriggerRumble {
            controller: 0,
            left: 90,
            right: 40
        },
        1.,
        2
    ));
    device.0.borrow_mut().frame.remove(0);
    device.0.borrow_mut().fail_stop = true;
    let mut sent = vec![];
    assert!(!pads.poll(3, false, |packet| {
        sent.push(packet);
        true
    }));
    assert_eq!(
        sent,
        [
            Input::Controller(Controller::default()),
            Input::Controller(Controller {
                number: 1,
                ..Default::default()
            })
        ]
    );
    assert!(!pads.feedback(RUMBLE, 1., 4));
    device.0.borrow_mut().fail_stop = false;
    assert!(matches!(
        frame(&mut pads, 5)[0],
        Input::ControllerArrival {
            number: 0,
            active_mask: 1,
            ..
        }
    ));
    assert!(pads.feedback(RUMBLE, 1., 6));
    assert_eq!(
        device.0.borrow().rumble,
        [
            (
                42,
                Motors {
                    main: [60, 40],
                    triggers: [0, 0]
                }
            ),
            (
                42,
                Motors {
                    main: [60, 40],
                    triggers: [90, 40]
                }
            ),
            (42, Motors::default()),
            (42, Motors::default()),
            (
                77,
                Motors {
                    main: [120, 80],
                    triggers: [0, 0]
                }
            )
        ]
    );
}

#[test]
fn pause_release_and_disconnect_survive_transport_failure() {
    let device = Device::default();
    device.0.borrow_mut().frame = vec![player(9)];
    let mut pads = Pads::new(device.clone());
    frame(&mut pads, 0);
    assert!(pads.feedback(RUMBLE, 1., 1));
    let mut sent = vec![];
    assert!(pads.pause(|p| {
        sent.push(p);
        true
    }));
    assert_eq!(
        sent,
        [Input::Controller(Controller {
            active_mask: 1,
            ..Default::default()
        })]
    );
    assert_eq!(
        device.0.borrow().rumble.last(),
        Some(&(9, Motors::default()))
    );
    assert!(!pads.feedback(RUMBLE, 1., 3));
    assert!(matches!(frame(&mut pads, 4)[0], Input::Controller(_)));
    assert!(!pads.disconnect(|_| false));
    assert_eq!(device.0.borrow().suspended, 2);
    sent.clear();
    assert!(pads.disconnect(|p| {
        sent.push(p);
        true
    }));
    assert_eq!(sent, [Input::Controller(Controller::default())]);
    assert!(pads.samples().is_empty());
    drop(pads);
    assert_eq!(device.0.borrow().suspended, 4);
}
