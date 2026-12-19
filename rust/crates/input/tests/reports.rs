//! Mirrors controller_{topology,battery,diagnostics,session_reset}_test.cpp,
//! switch_motion_policy_test.cpp and console_motion_test.cpp.
use artemis_input::*;

fn pads(count: usize) -> Input {
    let mut session = Input::default();
    session.controllers.handheld = true;
    assert!(session.controllers.update(
        &vec![Pad::default(); count],
        &Mapping::default(),
        false,
        |_| true
    ));
    session
}

#[test]
fn topology_clamps_and_reannounces_all_players_after_disconnect() {
    assert_eq!(connected_players(-1).count(), 0);
    assert_eq!(connected_players(9).collect::<Vec<_>>(), [1, 2, 3, 4, 5]);
    let mut session = pads(8);
    assert_eq!(
        session.controllers.diagnostics(4).unwrap().identity,
        Identity::Controller
    );
    assert!(session.controllers.diagnostics(5).is_none());
    let mut released = vec![];
    assert!(session.disconnect(|e| {
        released.push(e);
        true
    }));
    assert_eq!(released.len(), 5);
    for (slot, e) in released.into_iter().enumerate() {
        assert_eq!(
            e,
            Event::Gamepad {
                slot: slot as u8,
                mask: 0,
                state: Gamepad::default()
            }
        );
        assert_eq!(
            session.controllers.diagnostics(slot),
            Some(Diagnostics::default())
        );
    }
    let mut next = vec![];
    session
        .controllers
        .update(&[Pad::default(); 2], &Mapping::default(), false, |e| {
            next.push(e);
            true
        });
    assert_eq!(
        next[..2],
        [
            Event::Arrival { slot: 0, mask: 3 },
            Event::Arrival { slot: 1, mask: 3 }
        ]
    );
}

#[test]
fn battery_levels_states_and_lower_joycon() {
    use BatteryState::*;
    for level in 0..=9 {
        let reading = Battery::from_npad(level, false, false, true);
        assert_eq!(reading.percentage, level.min(4) as u8 * 25);
        assert_eq!(reading.state, Discharging);
    }
    assert_eq!(Battery::from_npad(2, true, false, true).state, NotCharging);
    assert_eq!(Battery::from_npad(4, true, false, true).state, Full);
    assert_eq!(Battery::from_npad(4, true, true, true).state, Charging);
    assert_eq!(
        Battery::from_npad(2, true, true, false),
        Battery {
            state: NotPresent,
            percentage: 255
        }
    );
    let left = Battery::from_npad(2, true, true, true);
    let right = Battery::from_npad(2, false, false, true);
    assert_eq!(Battery::pair(left, right), left);
    assert_eq!(
        Battery::pair(Battery::from_npad(4, true, true, true), right),
        right
    );
}

#[test]
fn battery_reports_retry_throttle_and_reset_on_hotplug() {
    let mut c = pads(1).controllers;
    let half = Battery::from_npad(2, false, false, true);
    let charging = Battery::from_npad(2, true, true, true);
    assert!(!c.battery(0, half, 1000, |_| false));
    assert!(c.battery(0, half, 1000, |e| e
        == Event::Battery {
            slot: 0,
            reading: half
        }));
    for now in [500, 1001, 30999] {
        assert!(c.battery(0, half, now, |_| panic!()));
    }
    assert!(c.battery(0, Battery::default(), 40000, |_| panic!()));
    let mut n = 0;
    for (now, reading) in [
        (31000, half),
        (31001, charging),
        (31002, Battery::from_npad(3, true, true, true)),
    ] {
        assert!(c.battery(0, reading, now, |_| {
            n += 1;
            true
        }));
    }
    assert_eq!(n, 3);
    c.update(&[], &Mapping::default(), false, |_| true);
    assert!(!c.battery(0, half, 31003, |_| panic!()));
    c.update(&[Pad::default()], &Mapping::default(), false, |_| true);
    assert!(
        c.battery(0, Battery::from_npad(3, true, true, true), 31003, |_| {
            n += 1;
            true
        })
    );
    assert_eq!(n, 4);
}

#[test]
fn native_diagnostics_and_combined_motor_stop_retry() {
    let mut input = pads(1);
    let c = &mut input.controllers;
    c.sample(
        &[Pad {
            buttons: [Button::B].into(),
            ..Default::default()
        }],
        &Mapping::default(),
    );
    c.native_motion(-1, Sensor::Accel, [1., 2., 3.], 1000, |_| true);
    for t in [1000, 1050] {
        c.native_motion(0, Sensor::Gyro, [0., 0., std::f32::consts::PI], t, |_| true);
    }
    assert!(c.rumble(0, false, [100, 200], 0.5, 1100, |_| true));
    assert!(c.rumble(0, true, [10, 20], 1.0, 1101, |event| event
        == Event::Rumble {
            slot: 0,
            motors: Motors {
                main: [50, 100],
                triggers: [10, 20]
            }
        }));
    let d = c.diagnostics(0).unwrap();
    assert_eq!(d.identity, Identity::Handheld);
    assert_eq!(d.state.flags, 0x2000);
    assert_eq!(d.acceleration[1], 2.);
    assert_eq!(d.gyroscope[2], 180.);
    assert_eq!((d.sample_rate_hz, d.dropped_samples), (20., 2));
    assert_eq!((d.last_rumble, d.last_rumble_ms), ([100, 200], 1100));
    assert!(!input.disconnect(|e| !matches!(e, Event::Rumble { .. })));
    let mut events = vec![];
    assert!(input.disconnect(|e| {
        events.push(e);
        true
    }));
    assert_eq!(
        events,
        [Event::Rumble {
            slot: 0,
            motors: Motors::default()
        }]
    );
}

#[test]
fn sensor_preference_and_native_policy() {
    use MotionHandle::*;
    let all = [Handheld, FullKey, JoyLeft, JoyRight];
    for i in 0..=4 {
        assert_eq!(select_motion_handle(None, &all[i..]), all.get(i).copied());
    }
    assert_eq!(select_motion_handle(Some(JoyRight), &all), Some(JoyRight));
    assert_eq!(select_motion_handle(Some(Handheld), &all[1..]), None);
    let mut c = pads(1).controllers;
    c.motion.enabled = false;
    c.native_motion(0, Sensor::Gyro, [1.; 3], 1, |_| panic!());
    assert!(!c.native_motion(5, Sensor::Accel, [0.; 3], 1, |_| panic!()));
}

// OLED probe from tests/console_motion_test.cpp, second sample of stage 4.
fn capture(number: u64) -> ConsoleSample {
    ConsoleSample {
        timestamp: 145435798021 + number,
        number,
        raw: [
            -0.03827605,
            -0.6481831,
            -0.73876953,
            0.2111218,
            0.018931843,
            0.0018143882,
            0.34662083,
            -0.067009285,
            -0.20681936,
            0.9124634,
        ],
    }
}

#[test]
fn oled_capture_decodes_and_rejects_invalid_samples() {
    let result = capture(263801).decode().unwrap();
    for (actual, expected) in result
        .into_iter()
        .flatten()
        .zip([0.37536, 7.24485, -6.35650, 76.00385, 0.65318, -6.81546])
    {
        assert!((actual - expected).abs() < 0.0001);
    }
    for (i, v) in [(0, f32::NAN), (2, 33.), (4, 21.), (9, 0.)] {
        let mut broken = capture(0);
        broken.raw[i] = v;
        assert!(broken.decode().is_none());
    }
}

#[test]
fn fallback_gates_acquisition_and_paces_each_sensor() {
    let mut input = pads(1);
    let c = &mut input.controllers;
    c.motion.request(0, Sensor::Accel, 10);
    c.motion.request(0, Sensor::Gyro, 50);
    let mut reports = [0, 0];
    for t in (0..=650).step_by(10) {
        c.native_motion(-2, Sensor::Accel, [0.; 3], t, |_| panic!());
        c.motion.allow_console = true;
        c.poll_console(
            t,
            || {
                assert!(t >= 500);
                Some(capture(t))
            },
            |e| {
                let Event::Motion { sensor, .. } = e else {
                    panic!()
                };
                reports[sensor as usize] += 1;
                true
            },
        );
    }
    assert_eq!(reports, [2, 8]);
    assert!(c.diagnostics(0).unwrap().handheld_fallback);
    c.native_motion(-1, Sensor::Accel, [0.; 3], 660, |_| true);
    assert!(!c.motion.console_active());
    assert!(!c.diagnostics(0).unwrap().handheld_fallback);
    c.release_all(1, |_| true);
    for t in [1000, 1250, 1500] {
        c.motion.observe_missing(t);
        c.poll_console(t, || Some(capture(t)), |_| panic!());
    }
    assert!(c.motion.console_active());
    c.poll_console(1751, || panic!(), |_| panic!());
    assert!(!c.motion.console_active());
    input.disconnect(|_| true);
    let c = &mut input.controllers;
    c.handheld = true;
    c.update(&[Pad::default()], &Mapping::default(), false, |_| true);
    c.motion.allow_console = true;
    for t in [2000, 2250, 2500, 2750] {
        c.motion.observe_missing(t);
        c.poll_console(t, || panic!(), |_| panic!());
    }
}

#[test]
fn fallback_watermark_stall_and_backoff() {
    let mut c = pads(1).controllers;
    c.motion.request(0, Sensor::Gyro, 60);
    c.motion.allow_console = true;
    let mut reports = vec![];
    for t in (0..=2700).step_by(100) {
        c.motion.observe_missing(t);
        c.poll_console(
            t,
            || {
                assert!(!(1800..2700).contains(&t));
                let mut s = capture(match t {
                    500 => 1,
                    600 => 10,
                    700 => 2,
                    2700 => 1,
                    _ => 2,
                });
                if t == 600 {
                    s.raw[1] = f32::NAN;
                }
                Some(s)
            },
            |_| {
                reports.push(t);
                true
            },
        );
    }
    assert_eq!(reports, [700]);
    assert!(c.motion.console_active());
    c.motion.observe_missing(2720);
    c.poll_console(
        2720,
        || Some(capture(2)),
        |_| {
            reports.push(2720);
            true
        },
    );
    assert_eq!(reports, [700, 2720]);
}
