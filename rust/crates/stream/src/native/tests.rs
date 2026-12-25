use super::*;
use std::ffi::c_char;
use std::{
    io::{Read, Write},
    mem::{offset_of, size_of},
    net::TcpListener,
    time::{Duration, Instant},
};

#[link(name = "stream_fixture", kind = "static")]
extern "C" {
    fn stream_layout(sizes: *const usize) -> i32;
    fn stream_fake_start(
        s: *mut ffi::Server,
        c: *mut StreamOptions,
        l: *mut ffi::Listener,
        v: *mut ffi::Video,
        a: *mut ffi::Audio,
        vc: *mut c_void,
        vf: i32,
        ac: *mut c_void,
        af: i32,
    ) -> i32;
    fn stream_fake_stop();
    fn stream_fake_terminate();
    fn stream_report_failure();
    fn stream_fake_text(text: *const std::ffi::c_char, len: u32) -> i32;
    fn stream_fake_touch(
        phase: u8,
        id: u32,
        x: f32,
        y: f32,
        p: f32,
        major: f32,
        minor: f32,
        rotation: u16,
    ) -> i32;
    fn stream_fake_pen(
        phase: u8,
        tool: u8,
        buttons: u8,
        x: f32,
        y: f32,
        p: f32,
        major: f32,
        minor: f32,
        rotation: u16,
        tilt: u8,
    ) -> i32;
    fn stream_fake_key(code: i16, action: c_char, mods: c_char, flags: c_char) -> i32;
    fn stream_fake_motion(n: u8, kind: u8, x: f32, y: f32, z: f32) -> i32;
    fn stream_fake_arrival(n: u8, mask: u16, kind: u8, buttons: u32, caps: u16) -> i32;
    fn stream_fake_pad_touch(n: u8, phase: u8, pad: u8, id: u32, x: f32, y: f32, p: f32) -> i32;
    fn stream_fake_battery(n: u8, state: u8, percent: u8) -> i32;
    fn stream_fake_controller(
        n: i16,
        mask: i16,
        buttons: i32,
        lt: u8,
        rt: u8,
        lx: i16,
        ly: i16,
        rx: i16,
        ry: i16,
    ) -> i32;
}

static INTERRUPTS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
extern "C" fn interrupt() {
    INTERRUPTS.fetch_add(1, Ordering::SeqCst);
}
extern "C" fn command(index: u8) -> i32 {
    if index == 255 {
        0
    } else {
        UNSUPPORTED
    }
}
extern "C" fn position(x: i16, y: i16, w: i16, h: i16) -> i32 {
    if (x, y, w, h) == (120, 720, 1280, 720) {
        0
    } else {
        -18
    }
}
extern "C" fn scroll(amount: i16) -> i32 {
    if amount == -120 {
        0
    } else {
        -19
    }
}
extern "C" fn features() -> u32 {
    3
}
extern "C" fn silence() -> u32 {
    1500
}

static FAKE: ffi::Api = ffi::Api {
    start: stream_fake_start,
    stop: stream_fake_stop,
    controller: stream_fake_controller,
    interrupt,
    command: Some(command),
    text: stream_fake_text,
    touch: stream_fake_touch,
    pen: stream_fake_pen,
    arrival: stream_fake_arrival,
    motion: stream_fake_motion,
    pad_touch: stream_fake_pad_touch,
    battery: stream_fake_battery,
    key: stream_fake_key,
    position,
    move_as_position: position,
    horizontal_scroll: scroll,
    features,
    silence,
};

#[derive(Clone, Default)]
struct Probe(Arc<Mutex<Vec<&'static str>>>, bool);
impl Probe {
    fn record(&self, s: &'static str) {
        self.0.lock().unwrap().push(s);
    }
}
impl VideoRenderer for Probe {
    fn capabilities(&self) -> u32 {
        1
    }
    fn setup(&self, format: VideoFormat) -> i32 {
        if self.1 {
            self.record("rollback video");
            return -1;
        }
        assert_eq!(
            format,
            VideoFormat {
                format: HEVC_MAIN10,
                width: 1280,
                height: 720,
                fps: 60
            }
        );
        self.record("setup");
        0
    }
    fn start(&self) {
        self.record("video start");
    }
    fn stop(&self) {
        self.record("video stop");
    }
    fn cleanup(&self) {
        self.record("video cleanup");
    }
    fn submit(&self, f: DecodeUnit<'_>) -> DecodeResult {
        assert!(f.idr && f.hdr);
        assert_eq!(
            (
                f.host_latency_tenths_ms,
                f.receive_us,
                f.enqueue_us,
                f.presentation_us,
                f.rtp_timestamp,
                f.color_space
            ),
            (123, 100, 105, 0x100000003, 0xdeadbeef, 2)
        );
        assert_eq!(
            f.fragments,
            &[
                Fragment {
                    kind: 1,
                    bytes: b"xy"
                },
                Fragment {
                    kind: 0,
                    bytes: b"abc"
                }
            ]
        );
        self.record("frame");
        if f.number == 42 {
            DecodeResult::Ok
        } else {
            DecodeResult::NeedIdr
        }
    }
}

impl AudioRenderer for Probe {
    fn capabilities(&self) -> u32 {
        8
    }
    fn init(&self, configuration: u32, opus: OpusConfig) -> i32 {
        if self.1 {
            self.record("rollback audio");
            return -1;
        }
        assert_eq!(configuration, SURROUND_51);
        assert_eq!(
            opus,
            OpusConfig {
                sample_rate: 48000,
                channel_count: 6,
                streams: 4,
                coupled_streams: 2,
                samples_per_frame: 240,
                mapping: [0, 4, 1, 2, 3, 5, 0, 0]
            }
        );
        self.record("init");
        0
    }
    fn start(&self) {
        self.record("audio start");
    }
    fn stop(&self) {
        self.record("audio stop");
    }
    fn cleanup(&self) {
        self.record("audio cleanup");
    }
    fn play(&self, p: Option<&[u8]>) {
        if let Some(packet) = p {
            assert_eq!(packet, b"a\0b");
            self.record("packet");
        } else {
            self.record("loss");
        }
    }
}

fn server(url: &str) -> ServerInfo<'_> {
    ServerInfo {
        address: "127.0.0.1",
        app_version: "7.1.431.-1",
        gfe_version: None,
        session_url: Some(url),
        codec_modes: 0x201,
    }
}

fn fake_session(probe: Probe, events: Arc<Mutex<Vec<Event>>>) -> Result<Stream, Error> {
    attempt(Startup::new(), probe.clone(), probe, move |ev| {
        events.lock().unwrap().push(ev)
    })
}

fn attempt(
    startup: Startup,
    video: Probe,
    audio: Probe,
    on_event: impl Fn(Event) + Send + Sync + 'static,
) -> Result<Stream, Error> {
    let mut options = StreamOptions::new([11; 16], [22; 16]);
    options.audio_configuration = SURROUND_51;
    options.video_formats |= HEVC_MAIN10;
    options.refresh_rate_x100 = 5994;
    Stream::start(
        &FAKE,
        server("rtsp://127.0.0.1:44444"),
        options,
        Handlers {
            startup,
            terminated: AtomicBool::new(false),
            video: Box::new(video),
            audio: Box::new(audio),
            event: Box::new(on_event),
        },
    )
}

// A real LiStartConnection against a rejecting loopback RTSP server. Allow
// optional TCP reachability probes that send no bytes before disconnecting.
fn rejected_start(delay_termination: bool) {
    let listen = || loop {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        // The well-known port would also probe unrelated services.
        if port != 48010 {
            break (listener, port);
        }
    };
    let (listener, port) = listen();
    // The stock parser dials the final number after a colon instead of
    // the authority. Keep that destination on a second test-only socket.
    let (decoy, other) = listen();
    let url = if delay_termination {
        format!("rtsp://127.0.0.1:{port}/stream?clock=12:34&source=local:{other}")
    } else {
        format!("rtsp://127.0.0.1:{port}/stream:{other}")
    };
    let expected = format!("OPTIONS {url} RTSP/1.0\r\n");
    decoy.set_nonblocking(true).unwrap();
    listener.set_nonblocking(true).unwrap();
    let worker = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            assert!(Instant::now() < deadline, "no loopback RTSP request");
            assert!(decoy.accept().is_err(), "dialed a path or query port");
            match listener.accept() {
                Ok((mut socket, _)) => {
                    socket.set_nonblocking(false).unwrap();
                    socket
                        .set_read_timeout(Some(Duration::from_secs(3)))
                        .unwrap();
                    let mut request = Vec::new();
                    let mut byte = [0];
                    while request.len() < 8192 && socket.read(&mut byte).unwrap() == 1 {
                        request.push(byte[0]);
                        if request.ends_with(b"\r\n\r\n") {
                            break;
                        }
                    }
                    if request.is_empty() {
                        continue;
                    }
                    let headers = std::str::from_utf8(&request).unwrap();
                    assert!(headers.starts_with(&expected));
                    assert!(headers.lines().any(|line| line == "Host: 127.0.0.1"));
                    socket
                        .write_all(b"RTSP/1.0 403 Forbidden\r\nCSeq: 1\r\n\r\n")
                        .unwrap();
                    return;
                }
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(5))
                }
                Err(err) => panic!("{err}"),
            }
        }
    });
    let events = Arc::new(Mutex::new(Vec::new()));
    let sink = events.clone();
    let mut options = StreamOptions::new([11; 16], [22; 16]);
    options.network = 0;
    // Allow common-c to use the provided URL instead of its deliberate
    // low-bitrate audio fallback target.
    options.bitrate_kbps = 20_000;
    struct NormalAudio;
    impl AudioRenderer for NormalAudio {
        fn init(&self, _: u32, _: OpusConfig) -> i32 {
            -1 // The fixture terminates before audio initialization.
        }
        fn play(&self, _: Option<&[u8]>) {}
    }
    let result = Stream::connect(
        server(&url),
        options,
        Probe::default(),
        NormalAudio,
        move |ev| {
            if delay_termination && ev == Event::StageStarting(4) {
                // Simulate a failing worker. The caller must not resume before
                // the delayed notification, even with an immediate retry.
                unsafe {
                    stream_report_failure();
                    stream_report_failure();
                }
            }
            if matches!(ev, Event::Terminated(_)) {
                std::thread::sleep(Duration::from_millis(25));
            }
            sink.lock().unwrap().push(ev);
        },
    );
    worker.join().unwrap();
    assert!(matches!(result, Err(Error::Start(403))));
    assert!(events.lock().unwrap().contains(&Event::StageFailed {
        stage: 4,
        code: 403
    }));
    assert!(ACTIVE.lock().unwrap().is_none());
    let recorded = events.lock().unwrap();
    assert_eq!(
        recorded
            .iter()
            .filter(|ev| matches!(ev, Event::Terminated(_)))
            .count(),
        usize::from(delay_termination)
    );
    if delay_termination {
        assert!(recorded
            .windows(2)
            .any(|pair| pair == [Event::Terminated(-100), Event::StageStarting(4)]));
    }
}

fn startup_cases() {
    let pending = Startup::new();
    let cancel = pending.interrupt_handle();
    assert!(cancel.interrupt());
    assert!(matches!(
        attempt(pending, Probe::default(), Probe::default(), |_| {}),
        Err(Error::Interrupted)
    ));
    assert!(!cancel.interrupt());
    assert_eq!(INTERRUPTS.load(Ordering::SeqCst), 0);

    let early = Startup::new();
    early.begin(interrupt).unwrap();
    assert!(early.interrupt_handle().interrupt());
    assert_eq!(INTERRUPTS.load(Ordering::SeqCst), 0);
    early.stage_started();
    early.stage_started();
    assert_eq!(INTERRUPTS.load(Ordering::SeqCst), 1);

    let startup = Startup::new();
    let stale = startup.interrupt_handle();
    let handle = stale.clone();
    let probe = Probe::default();
    let result = attempt(startup, probe.clone(), probe.clone(), move |ev| {
        if ev == Event::StageStarting(9) {
            let handle = handle.clone();
            std::thread::spawn(move || handle.interrupt())
                .join()
                .unwrap();
        }
    });
    assert!(matches!(result, Err(Error::Interrupted)));
    assert!(probe.0.lock().unwrap().ends_with(&[
        "audio stop",
        "audio cleanup",
        "video stop",
        "video cleanup"
    ]));
    let retry = Startup::new();
    let completed = retry.interrupt_handle();
    let old = stale.clone();
    let stream = attempt(retry, Probe::default(), Probe::default(), move |_| {
        old.interrupt();
    })
    .unwrap();
    assert!(!completed.interrupt());
    assert!(!stale.interrupt());
    assert_eq!(INTERRUPTS.load(Ordering::SeqCst), 2);
    drop(stream);
}

fn renderer_failures() {
    let bad = Probe(Arc::default(), true);
    assert!(matches!(
        attempt(Startup::new(), bad.clone(), Probe::default(), |_| {}),
        Err(Error::Start(-3))
    ));
    assert_eq!(*bad.0.lock().unwrap(), ["rollback video"]);
    let good = Probe::default();
    assert!(matches!(
        attempt(Startup::new(), good.clone(), bad.clone(), |_| {}),
        Err(Error::Start(-4))
    ));
    assert_eq!(*bad.0.lock().unwrap(), ["rollback video", "rollback audio"]);
    assert_eq!(
        *good.0.lock().unwrap(),
        ["setup", "video start", "video stop", "video cleanup"]
    );
    assert!(ACTIVE.lock().unwrap().is_none());
}

fn input_cases(stream: &Stream) {
    assert_eq!(
        stream.host_features(),
        PEN_TOUCH_EVENTS | CONTROLLER_TOUCH_EVENTS
    );
    assert_eq!(stream.send_text("A\0🎮"), Ok(()));
    assert_eq!(stream.send_text(""), Ok(()));
    assert_eq!(stream.send_server_command(255), Ok(()));
    assert_eq!(
        stream.send_server_command(0),
        Err(Error::Input(UNSUPPORTED))
    );
    let contact = Contact {
        x: 0.5,
        y: 0.75,
        pressure: 0.25,
        major: 1.,
        minor: 0.5,
        rotation_degrees: None,
    };
    for input in [
        Input::RawKey {
            code: 0x8041,
            pressed: true,
            modifiers: 3,
        },
        Input::Key {
            code: 0x8041,
            pressed: false,
            modifiers: 3,
        },
        Input::MousePosition {
            x: 120,
            y: 720,
            width: 1280,
            height: 720,
        },
        Input::MouseMoveAsPosition {
            dx: 120,
            dy: 720,
            width: 1280,
            height: 720,
        },
        Input::HorizontalScroll(-120),
        Input::Touch {
            phase: TouchPhase::Move,
            pointer: 0xf1234567,
            contact,
        },
        Input::Pen {
            phase: TouchPhase::Move,
            tool: 2,
            buttons: 1,
            contact,
            tilt_degrees: None,
        },
        Input::ControllerArrival {
            number: 15,
            active_mask: 0x8001,
            kind: 3,
            buttons: 0x10000,
            capabilities: 0x22,
        },
        Input::ControllerBattery {
            number: 15,
            state: 3,
            percent: None,
        },
        Input::ControllerMotion {
            number: 15,
            kind: Motion::Gyroscope,
            axes: [-25., 15., 0.5],
        },
        Input::ControllerTouch {
            number: 15,
            pad: 1,
            phase: TouchPhase::Down,
            pointer: 543,
            x: 0.5,
            y: 0.25,
            pressure: 1.,
        },
    ] {
        assert_eq!(stream.send(input), Ok(()), "{input:?}");
    }
    for invalid in [
        Input::MousePosition {
            x: 0,
            y: 0,
            width: 0,
            height: 10,
        },
        Input::Touch {
            phase: TouchPhase::Down,
            pointer: 1,
            contact: Contact {
                x: f32::NAN,
                ..contact
            },
        },
        Input::ControllerMotion {
            number: 0,
            kind: Motion::Accelerometer,
            axes: [f32::INFINITY, 0., 0.],
        },
        Input::ControllerBattery {
            number: 0,
            state: 1,
            percent: Some(101),
        },
        Input::ControllerArrival {
            number: 16,
            active_mask: 0,
            kind: 0,
            buttons: 0,
            capabilities: 0,
        },
    ] {
        assert!(matches!(stream.send(invalid), Err(Error::Invalid(_))));
    }
}

#[test]
fn native_lifecycle() {
    // Serialize the scenarios because the native state is process-global.
    let sizes = [
        size_of::<ffi::Server>(),
        size_of::<StreamOptions>(),
        size_of::<ffi::Listener>(),
        size_of::<ffi::Video>(),
        size_of::<ffi::Audio>(),
        size_of::<OpusConfig>(),
        size_of::<ffi::Frame>(),
        size_of::<ffi::Entry>(),
        offset_of!(StreamOptions, input_key),
        offset_of!(ffi::Frame, receive_us),
        offset_of!(ffi::Frame, buffers),
        offset_of!(ffi::Listener, triggers),
    ];
    assert_eq!(unsafe { stream_layout(sizes.as_ptr()) }, 1);
    assert_eq!(launch_query(), "&corever=1");
    assert!(matches!(
        Stream::connect(
            server("rtsp://bad\0url"),
            StreamOptions::new([0; 16], [0; 16]),
            Probe::default(),
            Probe::default(),
            |_| {}
        ),
        Err(Error::Invalid(_))
    ));
    rejected_start(true);
    rejected_start(false);
    startup_cases();
    renderer_failures();
    let events = Arc::new(Mutex::new(Vec::new()));
    let probe = Probe::default();
    let stream = fake_session(probe.clone(), events.clone()).unwrap();
    input_cases(&stream);
    assert!(matches!(
        fake_session(probe.clone(), events.clone()),
        Err(Error::Busy)
    ));
    let mut c = Controller {
        number: 15,
        active_mask: 0x8001,
        buttons: 0x11000,
        triggers: [255, 128],
        left: [i16::MIN, i16::MAX],
        right: [2, -3],
    };
    assert_eq!(stream.send(Input::Controller(c)), Ok(()));
    c.number = 0;
    assert_eq!(stream.send(Input::Controller(c)), Err(Error::Input(-9)));
    c.number = 16;
    assert!(matches!(
        stream.send(Input::Controller(c)),
        Err(Error::Invalid(_))
    ));
    assert_eq!(dispatch(-1, |_| panic!("renderer panic")), -1);
    std::thread::spawn(|| unsafe { stream_fake_terminate() })
        .join()
        .unwrap();
    assert_eq!(
        *events.lock().unwrap(),
        [
            Event::StageStarting(9),
            Event::StageComplete(9),
            Event::Started,
            Event::Status(1),
            Event::Rumble {
                controller: 2,
                low: 65535,
                high: 32768
            },
            Event::TriggerRumble {
                controller: 3,
                left: 10,
                right: 20
            },
            Event::Hdr(true),
            Event::MotionRate {
                controller: 1,
                kind: 2,
                hz: 100
            },
            Event::Terminated(-101)
        ]
    );
    stream.stop();
    assert_eq!(
        *probe.0.lock().unwrap(),
        [
            "setup",
            "video start",
            "init",
            "audio start",
            "frame",
            "frame",
            "packet",
            "loss",
            "audio stop",
            "audio cleanup",
            "video stop",
            "video cleanup"
        ]
    );
    assert_eq!(Arc::strong_count(&probe.0), 1);
    drop(fake_session(Probe::default(), events).unwrap());
    assert!(ACTIVE.lock().unwrap().is_none());
}
