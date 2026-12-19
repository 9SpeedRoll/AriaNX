use super::*;
use artemis_stream::{Controller, Fragment};

fn key(pressed: bool) -> Command {
    Command::Input(Input::Key {
        code: 65,
        pressed,
        modifiers: 0,
    })
}

fn queued(commands: impl IntoIterator<Item = Command>) -> Receiver {
    let (tx, rx) = Sender::channel();
    for command in commands {
        assert!(tx.offer(command));
    }
    rx
}

#[test]
fn queue_full_between_press_and_release_preserves_order() {
    let release = Input::MouseButton {
        button: 1,
        pressed: false,
    };
    let cancel = Input::Touch {
        pointer: 1,
        phase: TouchPhase::Cancel,
        contact: Default::default(),
    };
    let rx = queued([
        key(true),
        key(false),
        Command::Input(release),
        Command::Input(cancel),
        Command::Text("a".into()),
    ]);
    let mut attempts = vec![];
    rx.run(&Cancellation::default(), |cmd| {
        attempts.push(match cmd {
            Command::Input(Input::Key { pressed: true, .. }) => "down",
            Command::Input(Input::Key { pressed: false, .. }) => "up",
            Command::Input(i) if *i == release => "mouse",
            Command::Input(i) if *i == cancel => "cancel",
            Command::Text(text) if text == "a" => "text",
            _ => panic!("unexpected command"),
        });
        match attempts.len() {
            2 | 3 | 5 | 7 | 9 => Err(StreamError::Input(FULL)),
            _ => Ok(()),
        }
    })
    .unwrap();
    assert_eq!(
        attempts,
        ["down", "up", "up", "up", "mouse", "mouse", "cancel", "cancel", "text", "text"]
    );
}

#[test]
fn accumulated_deltas_are_never_replayed() {
    let rx = queued(
        [
            Input::MouseMove(1, 2),
            Input::MouseMoveAsPosition {
                dx: 3,
                dy: 2,
                width: 100,
                height: 100,
            },
            Input::Scroll(240),
            Input::HorizontalScroll(120),
        ]
        .map(Command::Input),
    );
    let mut attempts = vec![];
    rx.run(&Cancellation::default(), |cmd| {
        let Command::Input(input) = cmd else {
            unreachable!()
        };
        attempts.push(*input);
        if attempts.len() < 5 {
            Err(StreamError::Input(FULL))
        } else {
            Ok(())
        }
    })
    .unwrap();
    assert_eq!(attempts.len(), 5);
    assert_eq!(&attempts[3..], &[Input::HorizontalScroll(120); 2]);
}

#[test]
fn control_channel_and_fatal_errors_are_never_retried() {
    for (command, code) in [
        (Command::Server(0), FULL),
        (key(false), -1),
        (key(true), INTERRUPTED),
    ] {
        let mut calls = 0;
        let result = queued([key(true), command]).run(&Cancellation::default(), |_| {
            calls += 1;
            assert!(calls <= 2);
            Err(StreamError::Input(if calls == 1 {
                UNSUPPORTED
            } else {
                code
            }))
        });
        assert_eq!(result, Err(StreamError::Input(code)));
        assert_eq!(calls, 2);
    }
}

#[test]
fn full_queue_preserves_arrival_press_release_and_unplug_order() {
    let arrival = Input::ControllerArrival {
        number: 0,
        active_mask: 1,
        kind: 0,
        buttons: 0,
        capabilities: 0,
    };
    let press = Input::Controller(Controller {
        active_mask: 1,
        buttons: 1,
        ..Controller::default()
    });
    let release = Input::Controller(Controller {
        active_mask: 1,
        ..Controller::default()
    });
    let unplug = Input::Controller(Controller::default());
    let rx = queued([arrival, press, release, unplug].map(Command::Input));
    let mut attempts = vec![];
    rx.run(&Cancellation::default(), |cmd| {
        let Command::Input(input) = cmd else {
            unreachable!()
        };
        attempts.push(*input);
        match attempts.len() {
            1 | 4 | 5 | 7 => Err(StreamError::Input(FULL)),
            _ => Ok(()),
        }
    })
    .unwrap();
    assert_eq!(
        attempts,
        [arrival, arrival, press, release, release, release, unplug, unplug]
    );
}

#[test]
fn saturated_ui_still_admits_disconnect_and_skips_stale_work() {
    let (tx, rx) = Sender::channel();
    assert!(tx.offer(Command::Server(0)));
    for _ in 1..CAPACITY {
        assert!(tx.offer(key(true)));
    }
    assert!(!tx.offer(Command::Text("late".into())));
    assert!(tx.offer(key(false)));
    assert!(tx.offer(Command::Input(Input::Controller(Controller::default()))));
    drop(tx);
    let cancel = Cancellation::default();
    cancel.cancel();
    let mut calls = 0;
    rx.run(&cancel, |cmd| {
        assert!(cmd.release());
        calls += 1;
        Ok(())
    })
    .unwrap();
    assert_eq!(calls, 2);
}

#[test]
fn cancel_mid_retry_bounds_the_whole_drain() {
    let cancel = Cancellation::default();
    let rx = queued(std::iter::once(key(true)).chain((0..64).map(|_| key(false))));
    let start = Instant::now();
    let mut calls = 0;
    rx.run(&cancel, |cmd| {
        assert!(start.elapsed() < Duration::from_secs(1));
        assert_eq!(cmd.release(), calls > 0);
        calls += 1;
        cancel.cancel();
        Err(StreamError::Input(FULL))
    })
    .unwrap();
    assert!(calls >= 2);
}

#[test]
fn input_only_acknowledges_media_without_devices() {
    let sink = Discard;
    assert_eq!(std::mem::size_of_val(&sink), 0);
    assert_eq!(
        sink.setup(VideoFormat {
            format: artemis_stream::H264,
            width: 1280,
            height: 720,
            fps: 60
        }),
        0
    );
    assert_eq!(
        sink.init(
            artemis_stream::STEREO,
            OpusConfig {
                sample_rate: 48000,
                channel_count: 2,
                streams: 1,
                coupled_streams: 1,
                samples_per_frame: 240,
                mapping: [0, 1, 0, 0, 0, 0, 0, 0],
            }
        ),
        0
    );
    for number in 0..100 {
        sink.play(Some(&[1]));
        sink.play(None);
        assert!(matches!(
            sink.submit(DecodeUnit {
                number,
                idr: number == 0,
                host_latency_tenths_ms: 0,
                receive_us: 0,
                enqueue_us: 0,
                presentation_us: 0,
                rtp_timestamp: 0,
                hdr: false,
                color_space: 0,
                fragments: &[Fragment {
                    kind: 0,
                    bytes: &[1]
                }],
            }),
            DecodeResult::Ok
        ));
    }
}
