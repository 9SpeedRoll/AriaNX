use super::*;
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

static FAKE: ffi::Api = ffi::Api {
    start: stream_fake_start,
    stop: stream_fake_stop,
    controller: stream_fake_controller,
};

#[derive(Clone, Default)]
struct Probe(Arc<Mutex<Vec<&'static str>>>);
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
    let mut options = StreamOptions::new([11; 16], [22; 16]);
    options.audio_configuration = SURROUND_51;
    options.video_formats |= HEVC_MAIN10;
    options.refresh_rate_x100 = 5994;
    Stream::start(
        &FAKE,
        server("rtsp://127.0.0.1:44444"),
        options,
        Handlers {
            video: Box::new(probe.clone()),
            audio: Box::new(probe),
            event: Box::new(move |ev| events.lock().unwrap().push(ev)),
        },
    )
}

// A real LiStartConnection against a rejecting loopback RTSP server. Allow
// optional TCP reachability probes that send no bytes before disconnecting.
fn rejected_start() {
    let (listener, port) = loop {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        // The well-known port would also probe unrelated services.
        if port != 48010 {
            break (listener, port);
        }
    };
    listener.set_nonblocking(true).unwrap();
    let worker = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            assert!(Instant::now() < deadline, "no loopback RTSP request");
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
                    assert!(request.starts_with(b"OPTIONS "));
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
    let url = format!("rtsp://127.0.0.1:{port}");
    let events = Arc::new(Mutex::new(Vec::new()));
    let sink = events.clone();
    let mut options = StreamOptions::new([11; 16], [22; 16]);
    options.network = 0;
    let result = Stream::connect(
        server(&url),
        options,
        Probe::default(),
        Probe::default(),
        move |ev| sink.lock().unwrap().push(ev),
    );
    worker.join().unwrap();
    assert!(matches!(result, Err(Error::Start(403))));
    assert!(events.lock().unwrap().contains(&Event::StageFailed {
        stage: 4,
        code: 403
    }));
    assert!(ACTIVE.lock().unwrap().is_none());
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
    rejected_start();
    rejected_start();
    let events = Arc::new(Mutex::new(Vec::new()));
    let probe = Probe::default();
    let stream = fake_session(probe.clone(), events.clone()).unwrap();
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
