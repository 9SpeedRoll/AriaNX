use crate::Protocol;
use std::io::{ErrorKind, Read, Write};
use std::net::{Ipv4Addr, TcpListener};
use std::time::Duration;

pub struct Server {
    listener: TcpListener,
    ports: [u16; 3],
    #[cfg(feature = "test-switch-rtsp")]
    expected: [u16; 3],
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
            #[cfg(feature = "test-switch-rtsp")]
            expected: ports,
            stage: 0,
            protocol,
        }
    }
    #[cfg(feature = "test-switch-rtsp")]
    pub fn expect_fixed(&mut self) {
        self.expected = super::ports::UDP;
    }
    pub fn port(&self) -> u16 {
        self.listener.local_addr().unwrap().port()
    }
    #[cfg(feature = "test-switch-rtsp")]
    fn check_setup(&self, channel: usize, mapped: u16) {
        // Only the actual C ABI records calls. An unpatched or stale archive
        // cannot pass by merely delivering packets on the advertised ports.
        let local = super::ports::UDP[channel];
        assert_eq!(
            artemis_remote::StreamPorts::take_test_setup(),
            [[local, self.ports[channel], mapped]]
        );
    }
    #[cfg(feature = "test-switch-rtsp")]
    pub fn check_refused(&self, channel: usize) {
        assert_eq!(self.stage, channel + 3);
        self.check_setup(channel, 0);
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
        // SETUP is synchronous. By the next RTSP request, exactly one call
        // must have completed for the preceding channel on the stream owner.
        #[cfg(feature = "test-switch-rtsp")]
        if (3..=5).contains(&self.stage) {
            self.check_setup(self.stage - 3, self.expected[self.stage - 3]);
        }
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
            "ANNOUNCE" => {
                assert!(data[..size].starts_with(b"v=0"));
                let mode = std::str::from_utf8(&data[..size])
                    .unwrap()
                    .lines()
                    .find_map(|line| line.strip_prefix("a=x-nv-video[0].encoderCscMode:"))
                    .map(str::trim);
                // Rec. 601 limited on launch, full range on resume.
                assert_eq!(
                    mode,
                    Some(if self.protocol == Protocol::SeparateInput {
                        "1"
                    } else {
                        "0"
                    })
                );
            }
            _ => (),
        }
        write!(socket, "{response}\r\n{sdp}").unwrap();
        self.stage += 1;
        self.stage == requests.len()
    }
}
