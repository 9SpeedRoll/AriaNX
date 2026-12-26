use super::*;
use artemis_stream::{Controller, Fragment};

fn ready() -> Ready {
    Ready {
        features: 0,
        server: artemis_host::parse_server_info(include_str!("../../../host/tests/server.xml"))
            .unwrap(),
    }
}

#[test]
fn stop_pumps_on_caller_until_owner_returns_and_joins_once() {
    let cancel = Cancellation::default();
    let token = cancel.clone();
    let (tx, rx) = Sender::channel();
    let (tick, pumped) = mpsc::channel();
    let owner = std::thread::spawn(move || -> Result<()> {
        pumped.recv_timeout(Duration::from_secs(2))?;
        assert!(token.cancelled());
        assert!(matches!(
            rx.rx.try_recv(),
            Err(mpsc::TryRecvError::Disconnected)
        ));
        Err("owner failure".into())
    });
    let caller = std::thread::current().id();
    let mut connection = Connection {
        status: Arc::new(AtomicI32::new(-1)),
        cancel,
        interrupt: Startup::new().interrupt_handle(),
        commands: Some(tx),
        events: mpsc::sync_channel(EVENT_CAPACITY).1,
        feedback: Arc::new(Feedback::new()),
        ready: Arc::new(OnceLock::new()),
        accepted: Arc::new(AtomicBool::new(false)),
        lost: Arc::new(OnceLock::new()),
        silent: Default::default(),
        #[cfg(all(target_os = "horizon", feature = "switch-media"))]
        failed_stage: Arc::new(OnceLock::new()),
        owner: Some(owner),
    };
    assert!(!connection.can_present());
    assert!(connection.server_info().is_none());
    connection.ready.set(ready()).unwrap();
    assert!(connection.can_present());
    let result = connection.stop_with_pump(|| {
        assert_eq!(std::thread::current().id(), caller);
        let _ = tick.send(());
    });
    assert_eq!(result.unwrap_err().to_string(), "owner failure");
    assert!(connection.owner.is_none());
    assert!(!connection.can_present());
    connection
        .stop_with_pump(|| panic!("already joined"))
        .unwrap();
}

#[test]
fn host_termination_during_join_vetoes_a_pending_decoder_restart() {
    for code in [None, Some(0), Some(-1)] {
        let (stop, wait) = mpsc::sync_channel(1);
        let lost = Arc::new(OnceLock::new());
        let callback = lost.clone();
        let owner = std::thread::spawn(move || -> Result<()> {
            wait.recv_timeout(Duration::from_secs(5))?;
            if let Some(code) = code {
                callback.set(code).unwrap();
            }
            Ok(())
        });
        let mut connection = Connection {
            status: Arc::new(AtomicI32::new(-1)),
            cancel: Cancellation::default(),
            interrupt: Startup::new().interrupt_handle(),
            commands: None,
            events: mpsc::sync_channel(EVENT_CAPACITY).1,
            feedback: Arc::new(Feedback::new()),
            ready: Arc::new(OnceLock::from(ready())),
            accepted: Arc::new(AtomicBool::new(true)),
            lost,
            silent: Default::default(),
            #[cfg(all(target_os = "horizon", feature = "switch-media"))]
            failed_stage: Arc::new(OnceLock::new()),
            owner: Some(owner),
        };
        assert!(connection.can_present());
        assert!(!connection.host_ended().unwrap());
        connection
            .stop_with_pump(|| {
                let _ = stop.try_send(());
            })
            .unwrap();
        match code {
            None => assert!(!connection.host_ended().unwrap()),
            Some(0) => assert!(connection.host_ended().unwrap()),
            Some(_) => assert_eq!(
                connection.host_ended().unwrap_err().to_string(),
                "Host ended the stream (-1)"
            ),
        }
    }
}

#[test]
fn host_drop_prevents_drawing_even_before_the_ui_reads_the_event() {
    for code in [0, -1] {
        let (stop, wait) = mpsc::channel();
        let owner = std::thread::spawn(move || -> Result<()> {
            wait.recv_timeout(Duration::from_secs(5))?;
            Ok(())
        });
        let mut connection = Connection {
            status: Arc::new(AtomicI32::new(-1)),
            cancel: Cancellation::default(),
            interrupt: Startup::new().interrupt_handle(),
            commands: None,
            events: mpsc::sync_channel(EVENT_CAPACITY).1,
            feedback: Arc::new(Feedback::new()),
            ready: Arc::new(OnceLock::from(ready())),
            accepted: Arc::new(AtomicBool::new(true)),
            lost: Arc::new(OnceLock::new()),
            silent: Default::default(),
            #[cfg(all(target_os = "horizon", feature = "switch-media"))]
            failed_stage: Arc::new(OnceLock::new()),
            owner: Some(owner),
        };
        assert!(connection.can_present());
        connection.lost.set(code).unwrap();
        assert!(!connection.can_present());
        assert!(!connection.finished());
        assert!(connection.features().is_some());
        stop.send(()).unwrap();
        connection.stop().unwrap();
        assert!(!connection.can_present());
    }
}

#[test]
fn full_event_fifo_preserves_latest_motor_and_sensor_stops() {
    let (tx, rx) = mpsc::sync_channel(EVENT_CAPACITY);
    let feedback = Feedback::new();
    for _ in 0..EVENT_CAPACITY {
        feedback.report(&tx, Event::Started);
    }
    let states = |controller, value| {
        [
            Event::Rumble {
                controller,
                low: value,
                high: value,
            },
            Event::TriggerRumble {
                controller,
                left: value,
                right: value,
            },
            Event::MotionRate {
                controller,
                kind: 1,
                hz: value,
            },
            Event::MotionRate {
                controller,
                kind: 2,
                hz: value,
            },
        ]
    };
    for value in (0..=128).rev() {
        for event in states(0, value) {
            feedback.report(&tx, event);
        }
    }
    for event in states(15, 3).into_iter().chain(states(u16::MAX, 5)) {
        feedback.report(&tx, event);
    }
    feedback.report(
        &tx,
        Event::MotionRate {
            controller: 0,
            kind: 3,
            hz: 99,
        },
    );
    assert_eq!(rx.try_iter().count(), EVENT_CAPACITY);
    let expected = states(0, 0).into_iter().chain(states(15, 3));
    assert_eq!(feedback.drain().next(), Some(states(0, 0)[0]));
    assert!(feedback.drain().eq(expected.skip(1)));
    assert_eq!(feedback.drain().next(), None);
}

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
fn queue_dwell_only_times_opted_in_input_and_resets_between_windows() {
    let (sender, receiver) = Sender::channel();
    let stats = sender.stats.clone();
    assert!(sender.offer(key(true)));
    sender
        .measure_input
        .store(true, std::sync::atomic::Ordering::Relaxed);
    assert!(sender.offer(Command::Server(1)));
    assert!(sender.offer(key(false)));
    drop(sender);
    let mut measured = vec![];
    receiver
        .run(
            &Cancellation::default(),
            || {},
            |_| {
                measured.push(stats.take_input_us().is_some());
                Ok(())
            },
        )
        .unwrap();
    assert_eq!(measured, [false, false, true]);
    assert_eq!(stats.take_input_us(), None);
    stats.observe(Duration::from_micros(7000));
    stats.observe(Duration::from_micros(460));
    assert_eq!(stats.take_input_us(), Some(7000));
    stats.observe(Duration::ZERO);
    assert_eq!(stats.take_input_us(), Some(0));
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
    rx.run(
        &Cancellation::default(),
        || {},
        |cmd| {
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
        },
    )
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
    rx.run(
        &Cancellation::default(),
        || {},
        |cmd| {
            let Command::Input(input) = cmd else {
                unreachable!()
            };
            attempts.push(*input);
            if attempts.len() < 5 {
                Err(StreamError::Input(FULL))
            } else {
                Ok(())
            }
        },
    )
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
        let result = queued([key(true), command]).run(
            &Cancellation::default(),
            || {},
            |_| {
                calls += 1;
                assert!(calls <= 2);
                Err(StreamError::Input(if calls == 1 {
                    UNSUPPORTED
                } else {
                    code
                }))
            },
        );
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
    rx.run(
        &Cancellation::default(),
        || {},
        |cmd| {
            let Command::Input(input) = cmd else {
                unreachable!()
            };
            attempts.push(*input);
            match attempts.len() {
                1 | 4 | 5 | 7 => Err(StreamError::Input(FULL)),
                _ => Ok(()),
            }
        },
    )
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
    rx.run(
        &cancel,
        || {},
        |cmd| {
            assert!(cmd.release());
            calls += 1;
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(calls, 2);
}

#[test]
fn cancel_mid_retry_bounds_the_whole_drain() {
    let cancel = Cancellation::default();
    let rx = queued(std::iter::once(key(true)).chain((0..64).map(|_| key(false))));
    let start = Instant::now();
    let mut calls = 0;
    rx.run(
        &cancel,
        || {},
        |cmd| {
            assert!(start.elapsed() < Duration::from_secs(1));
            assert_eq!(cmd.release(), calls > 0);
            calls += 1;
            cancel.cancel();
            Err(StreamError::Input(FULL))
        },
    )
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

#[test]
fn the_link_is_watched_without_any_input_to_send() {
    let (tx, rx) = Sender::channel();
    let watches = std::sync::atomic::AtomicUsize::new(0);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            rx.run(
                &Cancellation::default(),
                || {
                    watches.fetch_add(1, Ordering::Relaxed);
                },
                |_| Ok(()),
            )
            .unwrap();
        });
        let start = Instant::now();
        while watches.load(Ordering::Relaxed) < 2 && start.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(WATCH);
        }
        drop(tx);
    });
    assert!(watches.load(Ordering::Relaxed) >= 2);
}
