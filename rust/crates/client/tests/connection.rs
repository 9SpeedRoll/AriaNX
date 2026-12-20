#![cfg(feature = "native-stream")]
use artemis_client::connection::{Connection, Discard, Request};
use artemis_client::control::{Endpoint, Result, Transport};
use artemis_host::App;
use artemis_stream::{
    AudioRenderer, DecodeResult, DecodeUnit, OpusConfig, VideoFormat, VideoRenderer,
};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::time::{Duration, Instant};

struct Probe;
impl AudioRenderer for Probe {
    fn init(&self, _: u32, _: OpusConfig) -> i32 {
        -1
    }
    fn play(&self, _: Option<&[u8]>) {}
}
impl VideoRenderer for Probe {
    fn setup(&self, _: VideoFormat) -> i32 {
        -1
    }
    fn submit(&self, _: DecodeUnit<'_>) -> DecodeResult {
        DecodeResult::NeedIdr
    }
}

enum Fixture {
    Launch(u16),
    ResumeWithoutUrl,
}
impl Transport for Fixture {
    fn send(&self, _: &str, request: &artemis_host::Request) -> Result<Vec<u8>> {
        if request.path.starts_with("/serverinfo?") {
            let info = include_str!("../../host/tests/server.xml");
            return Ok(match self {
                Self::Launch(_) => info.as_bytes().to_vec(),
                Self::ResumeWithoutUrl => info
                    .replace("0</currentgame>", "11</currentgame>")
                    .into_bytes(),
            });
        }
        if request.path.starts_with("/applist?") {
            assert!(request.https);
            return Ok(br#"<root status_code="200"><App><ID>11</ID><AppTitle>Test</AppTitle></App></root>"#.to_vec());
        }
        let Self::Launch(port) = self else {
            assert!(request.https && request.path.starts_with("/resume?"));
            return Ok(br#"<root status_code="200"><resume>1</resume></root>"#.to_vec());
        };
        assert!(request.https && request.path.starts_with("/launch?"));
        assert!(request.path.contains("&appid=11&"));
        assert!(request.path.contains("&rikeyid=0&"));
        let key = request
            .path
            .split_once("&rikey=")
            .unwrap()
            .1
            .split('&')
            .next()
            .unwrap();
        assert!(key.len() == 32 && key.bytes().all(|c| c.is_ascii_hexdigit()));
        Ok(format!(r#"<root status_code="200"><gamesession>1</gamesession><sessionUrl0>rtsp://127.0.0.1:{port}</sessionUrl0></root>"#).into_bytes())
    }
}

fn request() -> Request {
    Request {
        app: App {
            id: 11,
            name: "Test".into(),
            uuid: String::new(),
            server_order: 0,
        },
        profile: Default::default(),
        encrypted: true,
        screen: (1280, 720),
        controllers: 1,
    }
}

#[cfg(any(feature = "switch-remote", feature = "switch-tailscale"))]
#[test]
fn relay_without_a_stream_lease_never_reaches_rtsp() {
    struct TcpOnly;
    impl artemis_client::control::Relay for TcpOnly {
        fn map_tcp(&self, _: u16, _: u16) -> Result<()> {
            Ok(())
        }
    }
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let endpoint = Endpoint::tunneled(
        "192.0.2.1".parse().unwrap(),
        artemis_host::Route::Loopback,
        std::sync::Arc::new(TcpOnly),
    )
    .unwrap();
    let client = endpoint
        .connect(Fixture::Launch(listener.local_addr().unwrap().port()))
        .unwrap();
    let mut owner = Connection::start(client, request(), Discard, Discard).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !owner.finished() {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        owner.stop().unwrap_err().to_string(),
        "Tunnel does not support UDP mapping"
    );
    assert!(owner.host_accepted());
    assert!(owner.features().is_none());
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[test]
fn cancellation_after_launch_or_resume_preserves_only_accepted_apps_for_exit() {
    struct CancelAfterReply {
        resume: bool,
        accepted: bool,
    }
    impl Transport for CancelAfterReply {
        fn send(&self, url: &str, request: &artemis_host::Request) -> Result<Vec<u8>> {
            if self.resume && request.path.starts_with("/serverinfo?") {
                return Ok(include_str!("../../host/tests/server.xml")
                    .replace("0</currentgame>", "11</currentgame>")
                    .into_bytes());
            }
            if request.path.starts_with("/resume?") {
                assert!(self.resume);
                let ack = u8::from(self.accepted);
                return Ok(
                    format!(r#"<root status_code="200"><resume>{ack}</resume></root>"#)
                        .into_bytes(),
                );
            }
            Fixture::Launch(48010).send(url, request)
        }
        fn send_cancellable(
            &self,
            url: &str,
            request: &artemis_host::Request,
            cancel: &artemis_client::pair::Cancellation,
        ) -> Result<Vec<u8>> {
            let response = self.send(url, request)?;
            if request.path.starts_with("/launch?") || request.path.starts_with("/resume?") {
                cancel.cancel();
            }
            Ok(response)
        }
    }
    for (resume, accepted) in [(false, true), (true, true), (true, false)] {
        let client = Endpoint::direct("127.0.0.1".parse().unwrap())
            .connect(CancelAfterReply { resume, accepted })
            .unwrap();
        let mut owner = Connection::start(client, request(), Discard, Discard).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !owner.finished() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(owner.stop().is_err());
        assert_eq!(owner.host_accepted(), accepted);
        assert!(owner.features().is_none());
    }
}

#[test]
fn rejected_native_start_is_joined_and_can_be_retried() {
    // Run serially: the native library has one process-global connection.
    for (input_only, resume) in [(false, false), (true, false), (false, true)] {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        assert_ne!(port, 48010);
        listener.set_nonblocking(true).unwrap();
        let client = if resume {
            // Exercise the real common-c RTSP dial after a successful host
            // resume with no session URL on a non-default GameStream base.
            Endpoint::direct(format!("127.0.0.1:{}", port - 21).parse().unwrap())
                .connect(Fixture::ResumeWithoutUrl)
        } else {
            Endpoint::direct("127.0.0.1".parse().unwrap()).connect(Fixture::Launch(port))
        }
        .unwrap();
        let req = request();
        let mut owner = if input_only {
            Connection::start(client, req, Discard, Discard)
        } else {
            Connection::start(client, req, Probe, Probe)
        }
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut options = false;
        while !owner.finished() {
            assert!(Instant::now() < deadline);
            if let Ok((mut socket, _)) = listener.accept() {
                socket.set_nonblocking(false).unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                let mut data = [0u8; 8192];
                let mut n = 0;
                while n < data.len() && !data[..n].ends_with(b"\r\n\r\n") {
                    if socket.read(&mut data[n..n + 1]).unwrap() == 0 {
                        break;
                    }
                    n += 1;
                }
                if n > 0 {
                    assert!(data[..n].starts_with(b"OPTIONS "));
                    options = true;
                    socket
                        .write_all(b"RTSP/1.0 403 Forbidden\r\nCSeq: 1\r\n\r\n")
                        .unwrap();
                }
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            options,
            "no RTSP request on the selected port (resume={resume})"
        );
        assert!(owner.features().is_none());
        assert!(owner.stop().is_err());
        assert!(owner.host_accepted());
        owner.stop().unwrap();
    }
}
