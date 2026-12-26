use artemis_host::{Request, Route, parse_server_info};
use if_addrs::IfAddr;
use std::{
    io,
    net::{Ipv4Addr, SocketAddrV4, UdpSocket},
    time::Duration,
};

pub const PC: Ipv4Addr = Ipv4Addr::new(192, 168, 247, 2);
pub const SWITCH: Ipv4Addr = Ipv4Addr::new(192, 168, 247, 1);
const DISCOVERY: u16 = 49371;
const TIMEOUT: Duration = Duration::from_millis(700);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    Checking,
    NoCable,
    AdapterError,
    NoHost,
    Waiting,
    SocketError,
    Ready,
    Paused,
}

impl State {
    pub fn message(&self) -> (&'static str, &'static str) {
        match self {
            Self::Checking => (
                "Checking the connection",
                "Looking for the wired adapter and a streaming host on this PC.",
            ),
            Self::NoCable => (
                "Waiting for your Switch",
                "Connect a USB-C data cable directly to this PC and run the USB display probe on your Switch.",
            ),
            Self::AdapterError => (
                "Check the USB adapter",
                "Make sure only one adapter has 192.168.247.2 with a /30 prefix. Reconnect the data cable.",
            ),
            Self::NoHost => (
                "Start the streaming host",
                "Start Rubylight, Apollo or another GameStream host on this PC. Allow connections on the USB adapter.",
            ),
            Self::Waiting => (
                "Waiting for a reply",
                "The host is ready. Keep the USB display probe open on the Switch. Aria Link will retry automatically.",
            ),
            Self::SocketError => (
                "Cannot reach the Switch",
                "Check the USB network adapter and its firewall settings. Aria Link will retry automatically.",
            ),
            Self::Ready => (
                "Host discovered",
                "Your Switch acknowledged this PC's address. The USB probe tests discovery only. Desktop streaming is still in development.",
            ),
            Self::Paused => (
                "Discovery paused",
                "Resume to offer this PC to your Switch again. You can leave the USB cable connected.",
            ),
        }
    }
}

fn adapter(addresses: impl Iterator<Item = (Ipv4Addr, u8)>) -> Result<(), State> {
    let mut matches = addresses.filter(|(ip, _)| *ip == PC);
    match (matches.next(), matches.next()) {
        (None, _) => Err(State::NoCable),
        (Some((_, 30)), None) => Ok(()),
        _ => Err(State::AdapterError),
    }
}

fn host_ready(addr: SocketAddrV4) -> bool {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .proxy(None)
        .max_redirects(0)
        .timeout_global(Some(TIMEOUT))
        .max_response_header_size(8192)
        .build()
        .into();
    let request = Request::server_info(false, Route::Direct);
    let Ok(mut response) = agent.get(format!("http://{addr}{}", request.path)).call() else {
        return false;
    };
    if response.status().as_u16() != 200 {
        return false;
    }
    let xml = response
        .body_mut()
        .with_config()
        .limit(65536)
        .read_to_string();
    xml.is_ok_and(|body| parse_server_info(&body).is_ok())
}

fn messages(nonce: u64, port: u16) -> (String, String) {
    (
        format!("ARIANX/1 OFFER {nonce:016x} {port}"),
        format!("ARIANX/1 ACK {nonce:016x}"),
    )
}

fn offer(local: Ipv4Addr, peer: SocketAddrV4, port: u16) -> io::Result<bool> {
    // Bind both ends of the discovery exchange. An ACK only indicates
    // delivery of the address. Pairing remains in the streaming client.
    let socket = UdpSocket::bind((local, 0))?;
    socket.connect(peer)?;
    socket.set_read_timeout(Some(TIMEOUT))?;
    let mut bytes = [0; 8];
    getrandom::fill(&mut bytes).map_err(|_| io::Error::other("Cannot create offer ID"))?;
    let (request, expected) = messages(u64::from_be_bytes(bytes), port);
    socket.send(request.as_bytes())?;
    let mut reply = [0; 128];
    match socket.recv(&mut reply) {
        Ok(len) => Ok(&reply[..len] == expected.as_bytes()),
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::TimedOut
                    | io::ErrorKind::WouldBlock
                    | io::ErrorKind::ConnectionReset
                    | io::ErrorKind::ConnectionRefused
            ) =>
        {
            Ok(false)
        }
        Err(e) => Err(e),
    }
}

pub fn discover(port: u16) -> State {
    let Ok(interfaces) = if_addrs::get_if_addrs() else {
        return State::AdapterError;
    };
    let addresses = interfaces
        .into_iter()
        .filter(|i| i.is_oper_up())
        .filter_map(|i| match i.addr {
            IfAddr::V4(addr) => Some((addr.ip, addr.prefixlen)),
            _ => None,
        });
    if let Err(state) = adapter(addresses) {
        return state;
    }
    negotiate(
        SocketAddrV4::new(PC, port),
        SocketAddrV4::new(SWITCH, DISCOVERY),
    )
}

fn negotiate(host: SocketAddrV4, peer: SocketAddrV4) -> State {
    if !host_ready(host) {
        return State::NoHost;
    }
    match offer(*host.ip(), peer, host.port()) {
        Ok(true) => State::Ready,
        Ok(false) => State::Waiting,
        Err(_) => State::SocketError,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{Read, Write},
        net::TcpListener,
        thread,
    };

    #[test]
    fn matches_switch_probe_test_vector() {
        // Keep in sync with switch/usb-display/tests.c, including the leading zero.
        let (offer, ack) = messages(0x0123456789abcdef, 47989);
        assert_eq!(offer, "ARIANX/1 OFFER 0123456789abcdef 47989");
        assert_eq!(ack, "ARIANX/1 ACK 0123456789abcdef");
    }

    #[test]
    fn require_one_matching_lease() {
        assert_eq!(
            adapter([(Ipv4Addr::LOCALHOST, 30)].into_iter()),
            Err(State::NoCable)
        );
        assert_eq!(adapter([(PC, 24)].into_iter()), Err(State::AdapterError));
        assert_eq!(adapter([(PC, 30); 2].into_iter()), Err(State::AdapterError));
        assert_eq!(adapter([(PC, 30)].into_iter()), Ok(()));
    }

    const XML: &str = r#"<root status_code="200"><hostname>PC</hostname><appversion>7.1.0</appversion><currentgame>0</currentgame><state>MJOLNIR_SERVER_FREE</state><PairStatus>0</PairStatus><ServerCodecModeSupport>1</ServerCodecModeSupport></root>"#;

    fn fixture(xml: &'static str, correct: bool) -> State {
        let ip = Ipv4Addr::LOCALHOST;
        let server = TcpListener::bind((ip, 0)).unwrap();
        let port = server.local_addr().unwrap().port();
        let switch = UdpSocket::bind((ip, 0)).unwrap();
        let peer = SocketAddrV4::new(ip, switch.local_addr().unwrap().port());
        switch
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let worker = thread::spawn(move || {
            let (mut conn, _) = server.accept().unwrap();
            let mut data = [0; 1024];
            let n = conn.read(&mut data).unwrap();
            assert!(data[..n].starts_with(b"GET /serverinfo?"));
            write!(
                conn,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{xml}",
                xml.len()
            )
            .unwrap();
            drop(conn);
            if xml != XML {
                return;
            }
            let (n, address) = switch.recv_from(&mut data).unwrap();
            let packet = std::str::from_utf8(&data[..n]).unwrap();
            let nonce = packet
                .strip_prefix("ARIANX/1 OFFER ")
                .unwrap()
                .strip_suffix(&format!(" {port}"))
                .unwrap();
            assert_eq!(nonce.len(), 16);
            assert!(
                nonce
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            );
            let ack = if correct { nonce } else { "stale" };
            switch
                .send_to(format!("ARIANX/1 ACK {ack}").as_bytes(), address)
                .unwrap();
        });
        let state = negotiate(SocketAddrV4::new(ip, port), peer);
        worker.join().unwrap();
        state
    }

    #[test]
    fn offer_requires_a_host_and_the_matching_ack() {
        assert_eq!(fixture("unrelated server", false), State::NoHost);
        assert_eq!(fixture(XML, false), State::Waiting);
        assert_eq!(fixture(XML, true), State::Ready);
    }
}
