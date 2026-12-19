use crate::Protocol;
use artemis_client::control::{Result, Transport};
use std::io::{ErrorKind, Read, Write};
use std::net::{Ipv4Addr, TcpListener};
use std::time::Duration;

/// Only /serverinfo, /applist and /launch are canned. Connection::start performs the
/// complete native RTSP negotiation against the listener below.
pub struct Fixture(pub u16, pub Protocol);
impl Transport for Fixture {
    fn send(&self, _: &str, request: &artemis_host::Request) -> Result<Vec<u8>> {
        if request.path.starts_with("/serverinfo?") {
            let info = include_str!("../../../host/tests/server.xml");
            return Ok(match self.1 {
                Protocol::EncryptedControl => info.as_bytes().to_vec(),
                Protocol::SeparateInput => info.replace("7.1.431.", "7.1.410.").into_bytes(),
            });
        }
        if request.path.starts_with("/applist?") {
            assert!(request.https);
            return Ok(br#"<root status_code="200"><App><ID>11</ID><AppTitle>Loopback</AppTitle></App></root>"#.to_vec());
        }
        assert!(request.https && request.path.starts_with("/launch?"));
        assert!(request.path.contains("&appid=11&"));
        Ok(format!(r#"<root status_code="200"><gamesession>1</gamesession><sessionUrl0>rtsp://127.0.0.1:{}</sessionUrl0></root>"#, self.0).into_bytes())
    }
}

pub struct Server {
    listener: TcpListener,
    ports: [u16; 3],
    stage: usize,
    protocol: Protocol,
}
impl Server {
    pub fn bind(ports: [u16; 3], protocol: Protocol) -> Self {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        Self {
            listener,
            ports,
            stage: 0,
            protocol,
        }
    }
    pub fn port(&self) -> u16 {
        self.listener.local_addr().unwrap().port()
    }
    pub fn poll(&mut self) -> bool {
        let requests: &[(&str, &str)] = match self.protocol {
            Protocol::SeparateInput => &[
                ("OPTIONS", ""),
                ("DESCRIBE", ""),
                ("SETUP", "streamid=audio/0/0"),
                ("SETUP", "streamid=video/0/0"),
                ("SETUP", "streamid=control/1/0"),
                ("ANNOUNCE", "streamid=video"),
                ("PLAY", "streamid=video"),
                ("PLAY", "streamid=audio"),
            ],
            Protocol::EncryptedControl => &[
                ("OPTIONS", ""),
                ("DESCRIBE", ""),
                ("SETUP", "streamid=audio/0/0"),
                ("SETUP", "streamid=video/0/0"),
                ("SETUP", "streamid=control/13/0"),
                ("ANNOUNCE", "streamid=control/13/0"),
                ("PLAY", "/"),
            ],
        };
        let (mut socket, peer) = match self.listener.accept() {
            Ok(pair) => pair,
            Err(e) if e.kind() == ErrorKind::WouldBlock => return false,
            Err(e) => panic!("accept failed: {e}"),
        };
        assert_eq!(peer.ip(), Ipv4Addr::LOCALHOST);
        socket.set_nonblocking(false).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        socket
            .set_write_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let mut data = [0u8; 16384];
        let mut n = 0;
        while !data[..n].ends_with(b"\r\n\r\n") {
            assert!(n < data.len(), "oversized RTSP header");
            if socket.read(&mut data[n..n + 1]).unwrap() == 0 {
                // The native resolver may test connectivity before OPTIONS.
                assert_eq!(n, 0);
                return false;
            }
            n += 1;
        }
        let header = std::str::from_utf8(&data[..n]).unwrap();
        let mut request = header.lines().next().unwrap().split_whitespace();
        let (method, target) = requests[self.stage];
        assert_eq!(request.next(), Some(method));
        if !target.is_empty() {
            assert_eq!(request.next(), Some(target));
        }
        let field = |name: &str| {
            header
                .lines()
                .filter_map(|l| l.split_once(':'))
                .find(|(k, _)| k.eq_ignore_ascii_case(name))
                .map(|(_, v)| v.trim())
        };
        let seq = field("CSeq").unwrap().parse::<u32>().unwrap();
        let size = field("Content-length")
            .unwrap_or("0")
            .parse::<usize>()
            .unwrap();
        assert!(size <= data.len(), "oversized RTSP body");
        socket.read_exact(&mut data[..size]).unwrap();
        let mut response = format!("RTSP/1.0 200 OK\r\nCSeq: {seq}\r\n");
        let mut sdp = "";
        match method {
            "DESCRIBE" => {
                sdp = concat!(
                    "v=0\r\ns=Loopback\r\nt=0 0\r\n",
                    "m=video 0 RTP/AVP 96\r\na=rtpmap:96 H264/90000\r\n",
                    "m=audio 0 RTP/AVP 97\r\na=rtpmap:97 opus/48000/2\r\n"
                );
                response.push_str(&format!(
                    "Content-Type: application/sdp\r\nContent-length: {}\r\n",
                    sdp.len()
                ));
            }
            "SETUP" => {
                let port = self.ports[self.stage - 2];
                response.push_str(&format!(
                    "Session: 123456;timeout=90\r\nTransport: unicast;server_port={port}\r\n"
                ));
            }
            "ANNOUNCE" => assert!(data[..size].starts_with(b"v=0")),
            _ => (),
        }
        write!(socket, "{response}\r\n{sdp}").unwrap();
        self.stage += 1;
        self.stage == requests.len()
    }
}
