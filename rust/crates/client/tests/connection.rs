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

struct Fixture(u16);
impl Transport for Fixture {
    fn send(&self, _: &str, request: &artemis_host::Request) -> Result<Vec<u8>> {
        if request.path.starts_with("/serverinfo?") {
            return Ok(include_bytes!("../../host/tests/server.xml").to_vec());
        }
        if request.path.starts_with("/applist?") {
            assert!(request.https);
            return Ok(br#"<root status_code="200"><App><ID>11</ID><AppTitle>Test</AppTitle></App></root>"#.to_vec());
        }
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
        Ok(format!(r#"<root status_code="200"><gamesession>1</gamesession><sessionUrl0>rtsp://127.0.0.1:{}</sessionUrl0></root>"#, self.0).into_bytes())
    }
}

#[test]
fn rejected_native_start_is_joined_and_can_be_retried() {
    for input_only in [false, true] {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        assert_ne!(port, 48010);
        listener.set_nonblocking(true).unwrap();
        let endpoint = Endpoint::direct("127.0.0.1".parse().unwrap());
        let client = endpoint.connect(Fixture(port)).unwrap();
        let req = Request {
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
        };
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
        assert!(options, "no RTSP request after launch");
        assert!(owner.features().is_none());
        assert!(owner.stop().is_err());
        owner.stop().unwrap();
    }
}
