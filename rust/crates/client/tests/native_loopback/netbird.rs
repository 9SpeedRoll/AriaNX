//! Test-owned localhost listeners stand in for the NetBird SDK. The production
//! lease selects the local port. Each relay forwards datagrams both ways to
//! the corresponding ephemeral socket held by the GameStream fixture.
use super::ports::UDP;
use artemis_client::control::{self, Endpoint};
use artemis_remote::{Lease, StreamPorts};
use socket2::{Domain, Socket, Type};
use std::{
    io::ErrorKind,
    net::{Ipv4Addr, SocketAddr, UdpSocket},
    sync::Arc,
};

// Endpoint normally maps NetBird TCP to fixed ports too. Keep TCP on the
// fixture's ephemeral listeners, delegating UDP to the production lease.
struct EphemeralTcp {
    ports: [u16; 3],
    lease: Arc<Lease>,
}

impl control::Relay for EphemeralTcp {
    fn map_tcp(&self, local: u16, remote: u16) -> control::Result<()> {
        if local != remote || !self.ports.contains(&local) {
            return Err("TCP destination outside fixture".into());
        }
        Ok(())
    }

    fn has_stream_tcp(&self, local: u16, remote: u16) -> bool {
        local == self.ports[1] && local == remote
    }

    fn prepare_for_streaming(&self) -> control::Result<()> {
        control::Relay::prepare_for_streaming(self.lease.as_ref())
    }

    fn stream_ports(self: Arc<Self>) -> control::Result<StreamPorts> {
        control::Relay::stream_ports(self.lease.clone())
    }
}

pub fn endpoint(host: &super::Host, rtsp: u16, lease: Lease) -> Endpoint {
    let address = host.endpoint.address.clone();
    let relay = EphemeralTcp {
        ports: [address.http_port(), host.https_port(), rtsp],
        lease: Arc::new(lease),
    };
    Endpoint::tunneled(address, artemis_host::Route::Loopback, Arc::new(relay)).unwrap()
}

fn bind(port: u16) -> UdpSocket {
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, None).unwrap();
    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    #[cfg(windows)]
    {
        socket.set_exclusive_address(true).unwrap();
        assert!(socket.exclusive_address().unwrap());
    }
    #[cfg(target_os = "linux")]
    {
        assert!(!socket.reuse_address().unwrap());
        assert!(!socket.reuse_port().unwrap());
    }
    socket.bind(&address.into()).unwrap_or_else(|err| {
        panic!("NetBird fixture requires exclusive UDP {address} before starting: {err}")
    });
    socket.set_nonblocking(true).unwrap();
    assert_eq!(socket.local_addr().unwrap().as_socket(), Some(address));
    socket.into()
}

pub struct Fixed {
    sockets: [UdpSocket; 3],
}

impl Fixed {
    pub fn reserve() -> Self {
        // Acquire every listener before any request. A busy port must fail
        // closed. Keep the same sockets through shutdown, with no rebind.
        Self {
            sockets: UDP.map(bind),
        }
    }

    pub fn relays(&self, advertised: [u16; 3]) -> [Relay<'_>; 3] {
        std::array::from_fn(|i| {
            assert!(!UDP.contains(&advertised[i]));
            Relay {
                socket: &self.sockets[i],
                server: SocketAddr::from((Ipv4Addr::LOCALHOST, advertised[i])),
                client: None,
                replied: false,
            }
        })
    }
}

pub struct Relay<'a> {
    socket: &'a UdpSocket,
    server: SocketAddr,
    client: Option<SocketAddr>,
    replied: bool,
}

impl Relay<'_> {
    pub fn poll(&mut self) {
        // Bound each turn so the session's existing deadline remains effective.
        let mut packet = [0; 4096];
        for _ in 0..32 {
            let (n, sender) = match self.socket.recv_from(&mut packet) {
                Ok(packet) => packet,
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(e) => panic!("NetBird fixture receive failed: {e}"),
            };
            assert_eq!(sender.ip(), Ipv4Addr::LOCALHOST);
            assert!(n > 0 && n < packet.len());
            let destination = if sender == self.server {
                self.replied = true;
                self.client.expect("reply before first client packet")
            } else {
                assert_eq!(*self.client.get_or_insert(sender), sender);
                self.server
            };
            assert_eq!(self.socket.send_to(&packet[..n], destination).unwrap(), n);
        }
    }

    pub fn check(&self) {
        assert!(
            self.client.is_some() && self.replied,
            "missing bidirectional NetBird traffic for {}",
            self.server
        );
    }
}
