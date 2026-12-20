//! One exclusive GameStream route. Both local transports are loopback-only.
use artemis_remote::ports::{Mapping, Protocol};
use std::{
    io::{self, Read, Write},
    net::{Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream, UdpSocket},
    time::{Duration, Instant},
};
use tsnx_core::netstack::{NetError, Netstack, SockId};

struct Stream {
    socket: TcpStream,
    overlay: SockId,
    upload: Vec<u8>,
    download: Vec<u8>,
    local_eof: bool,
    remote_eof: bool,
    last: Instant,
}

impl Stream {
    fn pump(&mut self, net: &mut Netstack, buf: &mut [u8]) -> bool {
        if self.last.elapsed() > Duration::from_secs(300) {
            return false;
        }
        if self.upload.is_empty() && !self.local_eof {
            match self.socket.read(buf) {
                Ok(0) => {
                    self.local_eof = true;
                    if net.shutdown_write(self.overlay).is_err() {
                        return false;
                    }
                }
                Ok(n) => self.upload.extend_from_slice(&buf[..n]),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                Err(_) => return false,
            }
        }
        if !self.upload.is_empty() {
            match net.send(self.overlay, &self.upload) {
                Ok(n) => {
                    self.upload.drain(..n);
                    self.last = Instant::now();
                }
                Err(NetError::WouldBlock) => {}
                Err(_) => return false,
            }
        }
        if self.download.is_empty() && !self.remote_eof {
            match net.recv(self.overlay, buf) {
                Ok(0) => {
                    self.remote_eof = true;
                    let _ = self.socket.shutdown(Shutdown::Write);
                }
                Ok(n) => self.download.extend_from_slice(&buf[..n]),
                Err(NetError::WouldBlock) => {}
                Err(_) => return false,
            }
        }
        if !self.download.is_empty() {
            match self.socket.write(&self.download) {
                Ok(0) => return false,
                Ok(n) => {
                    self.download.drain(..n);
                    self.last = Instant::now();
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                Err(_) => return false,
            }
        }
        !(self.local_eof && self.remote_eof)
    }
}

enum Listener {
    Tcp(TcpListener),
    Udp {
        socket: UdpSocket,
        overlay: SockId,
        client: Option<SocketAddr>,
    },
}
pub(crate) struct Relay {
    host: Ipv4Addr,
    listeners: Vec<(Mapping, Listener)>,
    streams: Vec<Stream>,
    buf: Vec<u8>,
}
impl Relay {
    pub fn new(host: Ipv4Addr) -> Self {
        Self {
            host,
            listeners: Vec::new(),
            streams: Vec::new(),
            buf: vec![0; 65536],
        }
    }
    pub fn bind(&mut self, net: &mut Netstack, ports: &[Mapping]) -> Result<(), &'static str> {
        let start = self.listeners.len();
        for &m in ports {
            if self.listeners.iter().any(|(old, _)| *old == m) {
                continue;
            }
            let mut bind = || -> io::Result<Listener> {
                if m.local == 0 || m.local != m.remote || self.listeners.len() >= 32 {
                    return Err(io::ErrorKind::InvalidInput.into());
                }
                let addr = (Ipv4Addr::LOCALHOST, m.local);
                match m.protocol {
                    Protocol::Tcp => {
                        let listener = TcpListener::bind(addr)?;
                        listener.set_nonblocking(true)?;
                        Ok(Listener::Tcp(listener))
                    }
                    Protocol::Udp => {
                        let socket = UdpSocket::bind(addr)?;
                        socket.set_nonblocking(true)?;
                        let overlay = net.udp_bind(0).map_err(|_| io::ErrorKind::AddrInUse)?;
                        Ok(Listener::Udp {
                            socket,
                            overlay,
                            client: None,
                        })
                    }
                }
            };
            match bind() {
                Ok(listener) => self.listeners.push((m, listener)),
                Err(_) => {
                    self.release(net, start);
                    return Err("Tailscale loopback listener unavailable");
                }
            }
        }
        Ok(())
    }
    fn release(&mut self, net: &mut Netstack, start: usize) {
        for (_, listener) in self.listeners.drain(start..) {
            if let Listener::Udp { overlay, .. } = listener {
                net.close(overlay);
            }
        }
    }
    pub fn stop(&mut self, net: &mut Netstack) {
        self.release(net, 0);
        for stream in self.streams.drain(..) {
            net.abort(stream.overlay);
        }
    }
    pub fn pump(&mut self, net: &mut Netstack) {
        for (m, listener) in &mut self.listeners {
            let remote = SocketAddr::from((self.host, m.remote));
            match listener {
                Listener::Tcp(server) => {
                    if self.streams.len() >= 16 {
                        continue;
                    }
                    let Ok((socket, src)) = server.accept() else {
                        continue;
                    };
                    if !src.ip().is_loopback() || socket.set_nonblocking(true).is_err() {
                        continue;
                    }
                    let _ = socket.set_nodelay(true);
                    if let Ok(overlay) = net.tcp_connect(remote) {
                        self.streams.push(Stream {
                            socket,
                            overlay,
                            upload: vec![],
                            download: vec![],
                            local_eof: false,
                            remote_eof: false,
                            last: Instant::now(),
                        });
                    }
                }
                Listener::Udp {
                    socket,
                    overlay,
                    client,
                } => {
                    for _ in 0..64 {
                        let Ok((n, src)) = socket.recv_from(&mut self.buf) else {
                            break;
                        };
                        if src.ip().is_loopback()
                            && net.udp_send_to(*overlay, &self.buf[..n], remote).is_ok()
                        {
                            *client = Some(src)
                        }
                    }
                    if let Some(dst) = *client {
                        for _ in 0..64 {
                            let Ok((n, src)) = net.udp_recv_from(*overlay, &mut self.buf) else {
                                break;
                            };
                            if src == remote {
                                let _ = socket.send_to(&self.buf[..n], dst);
                            }
                        }
                    }
                }
            }
        }
        self.streams.retain_mut(|s| {
            if s.pump(net, &mut self.buf[..16384]) {
                true
            } else {
                net.close(s.overlay);
                false
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tsnx_core::time::Instant as Tick;
    fn stack(last: u8) -> Netstack {
        tsnx_core::rng::seed(&[last; 32]);
        let mut n = Netstack::new(Tick::from_nanos(0));
        n.set_addresses(&[Ipv4Addr::new(127, 0, 0, last).into()]);
        n
    }
    fn exchange(a: &mut Netstack, b: &mut Netstack, t: u64) {
        let now = Tick::from_nanos(t * 1_000_000);
        a.poll(now);
        for p in a.take_outbound() {
            b.inject(p);
        }
        b.poll(now);
        for p in b.take_outbound() {
            a.inject(p);
        }
        a.poll(now);
    }
    #[test]
    fn virtual_udp_round_trip_and_release() {
        let (mut a, mut b) = (stack(2), stack(3));
        let reserve = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = reserve.local_addr().unwrap().port();
        drop(reserve);
        let mut relay = Relay::new(Ipv4Addr::new(127, 0, 0, 3));
        let m = Mapping {
            protocol: Protocol::Udp,
            local: port,
            remote: port,
        };
        relay.bind(&mut a, &[m, m]).unwrap();
        let remote = b.udp_bind(port).unwrap();
        let local = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        local
            .set_read_timeout(Some(Duration::from_secs(1)))
            .unwrap();
        local
            .send_to(b"hello", (Ipv4Addr::LOCALHOST, port))
            .unwrap();
        let mut buf = [0; 16];
        for t in 1..100 {
            relay.pump(&mut a);
            exchange(&mut a, &mut b, t);
            if let Ok((n, src)) = b.udp_recv_from(remote, &mut buf) {
                assert_eq!(&buf[..n], b"hello");
                b.udp_send_to(remote, b"reply", src).unwrap();
                exchange(&mut a, &mut b, t + 1);
                relay.pump(&mut a);
                break;
            }
        }
        let n = local.recv(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"reply");
        relay.stop(&mut a);
        assert!(UdpSocket::bind((Ipv4Addr::LOCALHOST, port)).is_ok());
    }
    #[test]
    fn tcp_virtual_stack_carries_both_directions() {
        let (mut a, mut b) = (stack(2), stack(3));
        let reserve = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = reserve.local_addr().unwrap().port();
        drop(reserve);
        let mut relay = Relay::new(Ipv4Addr::new(127, 0, 0, 3));
        let m = Mapping {
            protocol: Protocol::Tcp,
            local: port,
            remote: port,
        };
        relay.bind(&mut a, &[m]).unwrap();
        let server = b.tcp_listen(port, 1).unwrap();
        let mut local = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
        local
            .set_read_timeout(Some(Duration::from_secs(1)))
            .unwrap();
        local.write_all(b"hello").unwrap();
        let mut accepted = None;
        let mut buf = [0; 5];
        for t in 1..200 {
            relay.pump(&mut a);
            exchange(&mut a, &mut b, t);
            if accepted.is_none() {
                accepted = b.tcp_accept(server).ok().map(|p| p.0);
            }
            if let Some(id) = accepted {
                if let Ok(5) = b.recv(id, &mut buf) {
                    assert_eq!(&buf, b"hello");
                    b.send(id, b"world").unwrap();
                }
            }
        }
        local.read_exact(&mut buf).unwrap();
        assert_eq!(&buf, b"world");
        relay.stop(&mut a);
    }
}
