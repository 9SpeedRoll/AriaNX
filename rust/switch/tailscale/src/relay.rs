//! One exclusive GameStream route. Both local transports are loopback-only.
use artemis_remote::ports::{Mapping, Protocol};
use std::{
    io::{self, Read, Write},
    net::{Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream, UdpSocket},
    time::{Duration, Instant},
};
use tsnx_core::netstack::{NetError, Netstack, SockId};

// Bounded metadata only. Never retain URLs, certificates or PINs.
static TRACE: std::sync::Mutex<std::collections::VecDeque<String>> =
    std::sync::Mutex::new(std::collections::VecDeque::new());

pub fn take_tcp_trace() -> std::collections::VecDeque<String> {
    TRACE.try_lock().map(|mut q| std::mem::take(&mut *q)).unwrap_or_default()
}

// Match the libnx socket workaround in TsLwipRelay.cpp. Never issue
// speculative accepts or reads on Horizon, even on nonblocking sockets.
#[cfg(target_os = "horizon")]
fn readable(socket: &impl std::os::fd::AsRawFd) -> Result<bool, ()> {
    extern "C" {
        fn artemis_tsnx_readable(fd: i32) -> i32;
    }
    // SAFETY: the borrowed socket stays live throughout this zero-timeout poll.
    match unsafe { artemis_tsnx_readable(socket.as_raw_fd()) } {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(()),
    }
}

#[cfg(not(target_os = "horizon"))]
fn readable<T>(_: &T) -> Result<bool, ()> {
    Ok(true)
}

struct Stream {
    port: u16,
    sent: usize,
    received: usize,
    opened: Instant,
    socket: TcpStream,
    overlay: SockId,
    upload: Vec<u8>,
    download: Vec<u8>,
    connected: bool,
    local_eof: bool,
    remote_eof: bool,
    last: Instant,
}

impl Stream {
    fn trace(&self, event: &str) {
        if let Ok(mut q) = TRACE.try_lock() {
            if q.len() >= 96 {
                q.pop_front();
            }
            q.push_back(format!(
                "TS TCP {:?} port={} {} ms={} tx={} rx={} local_fin={} remote_fin={}",
                self.overlay, self.port, event, self.opened.elapsed().as_millis(),
                self.sent, self.received, self.local_eof, self.remote_eof
            ));
        }
    }
    fn pump(&mut self, net: &mut Netstack, buf: &mut [u8]) -> bool {
        if self.last.elapsed() > Duration::from_secs(300) {
            return false;
        }
        // The loopback client can write and half-close before the virtual
        // three-way handshake finishes. Do not deliver FIN in SYN-SENT.
        if !self.connected {
            let ready = net.readiness(self.overlay);
            if !ready.writable && !ready.readable {
                return !ready.hup && self.last.elapsed() < Duration::from_secs(20);
            }
            self.connected = true;
            self.trace("connected");
        }
        let read_local = if self.upload.is_empty() && !self.local_eof {
            match readable(&self.socket) {
                Ok(ready) => ready,
                Err(()) => {
                    self.trace("poll-failed");
                    return false;
                }
            }
        } else {
            false
        };
        if read_local {
            match self.socket.read(buf) {
                Ok(0) => {
                    self.local_eof = true;
                    if net.shutdown_write(self.overlay).is_err() {
                        return false;
                    }
                }
                Ok(n) => self.upload.extend_from_slice(&buf[..n]),
                Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted) => {}
                Err(_) => return false,
            }
        }
        if !self.upload.is_empty() {
            match net.send(self.overlay, &self.upload) {
                Ok(n) => {
                    self.upload.drain(..n);
                    self.sent += n;
                    if self.sent <= 8192 {
                        self.trace("queued");
                    }
                    self.last = Instant::now();
                }
                Err(NetError::WouldBlock) => {}
                Err(_) => return false,
            }
        }
        if self.download.is_empty() && !self.remote_eof && net.readiness(self.overlay).readable {
            match net.recv(self.overlay, buf) {
                Ok(0) => {
                    self.remote_eof = true;
                    let _ = self.socket.shutdown(Shutdown::Write);
                }
                Ok(n) => {
                    self.download.extend_from_slice(&buf[..n]);
                    self.received += n;
                    if self.received == n {
                        self.trace("reply");
                    }
                }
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
                Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted) => {}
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
    pub stats: crate::udp::Stats,
    host: Ipv4Addr,
    listeners: Vec<(Mapping, Listener)>,
    streams: Vec<Stream>,
    buf: Vec<u8>,
}
impl Relay {
    pub fn new(host: Ipv4Addr) -> Self {
        Self {
            host,
            stats: Default::default(),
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
            stream.trace("route-stop");
            net.abort(stream.overlay);
        }
    }
    pub fn pump(&mut self, net: &mut Netstack) {
        for (m, listener) in &mut self.listeners {
            let remote = SocketAddr::from((self.host, m.remote));
            match listener {
                Listener::Tcp(server) => {
                    if self.streams.len() >= 16 || readable(server) != Ok(true) {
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
                        let stream = Stream {
                            port: m.remote,
                            sent: 0,
                            received: 0,
                            opened: Instant::now(),
                            socket,
                            overlay,
                            upload: vec![],
                            download: vec![],
                            connected: false,
                            local_eof: false,
                            remote_eof: false,
                            last: Instant::now(),
                        };
                        stream.trace("accepted");
                        self.streams.push(stream);
                    }
                }
                Listener::Udp {
                    socket,
                    overlay,
                    client,
                } => {
                    for _ in 0..64 {
                        if readable(socket) != Ok(true) {
                            break;
                        }
                        match socket.recv_from(&mut self.buf) {
                            Ok((n, src)) if src.ip().is_loopback() => {
                                if net.udp_send_to(*overlay, &self.buf[..n], remote).is_ok() {
                                    *client = Some(src);
                                } else {
                                    self.stats.counters.upstream_errors += 1;
                                }
                            }
                            Ok(_) => self.stats.counters.unexpected_source += 1,
                            Err(e) => {
                                if e.kind() != io::ErrorKind::WouldBlock {
                                    self.stats.counters.upstream_errors += 1;
                                }
                                break;
                            }
                        }
                    }
                    if let Some(dst) = *client {
                        // Match the outer transport read limit. Keep client-to-peer
                        // reads at 64, the Switch outbound packet queue capacity.
                        for i in 0..crate::udp::DRAIN {
                            let (n, src, queued) = match net.udp_recv_timed(*overlay, &mut self.buf)
                            {
                                Ok(packet) => packet,
                                Err(NetError::WouldBlock) => break,
                                Err(_) => {
                                    self.stats.counters.forward_errors += 1;
                                    break;
                                }
                            };
                            if i + 1 == crate::udp::DRAIN {
                                self.stats.counters.full_drains += 1;
                            }
                            if src != remote {
                                self.stats.counters.unexpected_source += 1;
                            } else if matches!(socket.send_to(&self.buf[..n], dst), Ok(written) if written == n)
                            {
                                self.stats.sent(queued);
                            } else {
                                self.stats.counters.forward_errors += 1;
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
                s.trace("closed");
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
    fn datagram(port: u16) -> Vec<u8> {
        let mut peer = stack(3);
        let socket = peer.udp_bind(port).unwrap();
        peer.udp_send_to(socket, &[7; 1024], ([127, 0, 0, 2], port).into())
            .unwrap();
        let packet = peer.take_outbound().next().unwrap();
        packet
    }

    #[test]
    fn udp_burst_replay() {
        // Controlled 60 Hz input, with a 3 ms service stall every twentieth
        // frame in the burst run. Only complete frames count as delivered.
        // This models service times and exercises the real virtual socket.
        fn summary(mut v: Vec<usize>) -> (usize, usize) {
            v.sort_unstable();
            (
                v.iter().sum::<usize>() / v.len(),
                v[(v.len() * 99).div_ceil(100) - 1],
            )
        }
        for burst in [false, true] {
            for tuned in [false, true] {
                let mut net = stack(2);
                let limit = if tuned {
                    crate::udp::configure(&mut net);
                    crate::udp::DRAIN
                } else {
                    net.configure_udp(64 * 1024, || 0);
                    net.set_budget(320 * 1024);
                    64
                };
                let id = net.udp_bind(5001).unwrap();
                let packet = datagram(5001);
                let mut ages = Vec::new();
                let mut times = Vec::new();
                let mut missing = 0;
                for frame in 1..=200 {
                    let spike = burst && frame % 20 == 0;
                    let count = if spike { 256 } else { 24 };
                    for _ in 0..count {
                        net.inject(packet.clone());
                    }
                    let received = (0..limit)
                        .take_while(|_| net.udp_recv_timed(id, &mut [0; 1024]).is_ok())
                        .count();
                    assert_eq!(net.buffer_usage(), 0);
                    missing += count - received;
                    if received == count {
                        let age = if spike { 3250 } else { 250 };
                        ages.push(age);
                        times.push(frame * 1_000_000 / 60 + age);
                    }
                }
                let p = net.take_udp_pressure();
                assert_eq!(missing as u64, p.socket_evicted);
                assert_eq!(times.len(), if burst && !tuned { 190 } else { 200 });
                let intervals = times.windows(2).map(|v| v[1] - v[0]).collect();
                println!("replay burst={burst} tuned={tuned} lost={missing} complete={} modeled avg/p99 us age={:?} interval={:?}",times.len(),summary(ages),summary(intervals));
            }
        }
    }

    #[test]
    fn udp_pressure_attributes_evictions_and_rejections() {
        let mut net = stack(2);
        crate::udp::configure(&mut net);
        let id = net.udp_bind(5001).unwrap();
        let packet = datagram(5001);
        for _ in 0..600 {
            net.inject(packet.clone());
        }
        let mut stats = crate::udp::Stats::default();
        let first = stats.snapshot(&mut net);
        assert!(first.peak_socket <= crate::udp::SOCKET_BYTES);
        assert_eq!(first.peak_socket, net.buffer_usage());
        assert!(first.socket_evictions > 0);
        assert_eq!(first.budget_evictions + first.rejected, 0);
        let mut received = 0;
        while net.udp_recv_timed(id, &mut [0; 1024]).is_ok() {
            received += 1;
        }
        assert_eq!(received + first.socket_evictions, 600);
        net.inject(packet.clone());
        net.set_budget(net.buffer_usage());
        net.inject(packet);
        net.udp_bind(5002).unwrap();
        net.inject(datagram(5002));
        let second = stats.snapshot(&mut net);
        assert_eq!(second.socket_evictions, first.socket_evictions);
        assert_eq!((second.budget_evictions, second.rejected), (1, 1));
    }

    #[test]
    fn udp_relay_bounds_each_pass_and_counts_failed_sends() {
        let mut net = stack(2);
        crate::udp::configure(&mut net);
        let overlay = net.udp_bind(5001).unwrap();
        let mut relay = Relay::new(Ipv4Addr::new(127, 0, 0, 3));
        // Mismatched address families force send_to to fail without network I/O.
        relay.listeners.push((
            Mapping {
                protocol: Protocol::Udp,
                local: 5001,
                remote: 5001,
            },
            Listener::Udp {
                socket: UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap(),
                overlay,
                client: Some("[::1]:5001".parse().unwrap()),
            },
        ));
        if let Listener::Udp { socket, .. } = &relay.listeners[0].1 {
            socket.set_nonblocking(true).unwrap();
        }
        let packet = datagram(5001);
        for _ in 0..257 {
            net.inject(packet.clone());
        }
        relay.pump(&mut net);
        assert_eq!(relay.stats.counters.forward_errors, 256);
        assert_eq!(relay.stats.counters.full_drains, 1);
        relay.pump(&mut net);
        let r = relay.stats.snapshot(&mut net);
        assert_eq!((r.forward_errors, r.forwarded), (257, 0));
        assert!(r.age.is_none());
    }

    #[test]
    fn virtual_udp_round_trip_and_release() {
        let (mut a, mut b) = (stack(2), stack(3));
        crate::udp::configure(&mut a);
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
        let report = relay.stats.snapshot(&mut a);
        assert_eq!(report.forwarded, 1);
        assert_eq!(report.age.unwrap().samples, 1);
        assert!(relay.stats.snapshot(&mut a).age.is_none());
        relay.stop(&mut a);
        assert!(UdpSocket::bind((Ipv4Addr::LOCALHOST, port)).is_ok());
    }
    #[test]
    fn back_to_back_tcp_requests_keep_the_final_reply_after_fin() {
        let (mut a, mut b) = (stack(2), stack(3));
        let reserve = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = reserve.local_addr().unwrap().port();
        drop(reserve);
        let mut relay = Relay::new(Ipv4Addr::new(127, 0, 0, 3));
        let m = Mapping { protocol: Protocol::Tcp, local: port, remote: port };
        relay.bind(&mut a, &[m]).unwrap();
        let server = b.tcp_listen(port, 4).unwrap();
        let mut tick = 0;
        for value in 1..=8 {
            let mut local = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
            local.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
            local.write_all(&[value]).unwrap();
            local.shutdown(Shutdown::Write).unwrap();
            let mut accepted = None;
            let mut sent = false;
            for _ in 0..100 {
                tick += 1;
                relay.pump(&mut a);
                exchange(&mut a, &mut b, tick);
                if accepted.is_none() {
                    accepted = b.tcp_accept(server).ok().map(|p| p.0);
                }
                if let Some(id) = accepted {
                    let mut byte = [0];
                    if !sent && b.recv(id, &mut byte) == Ok(1) {
                        assert_eq!(byte, [value]);
                        assert_eq!(b.send(id, &[value; 2048]).unwrap(), 2048);
                        b.shutdown_write(id).unwrap();
                        sent = true;
                    }
                }
            }
            let mut reply = Vec::new();
            local.read_to_end(&mut reply).unwrap();
            assert_eq!(reply, vec![value; 2048]);
            b.close(accepted.unwrap());
            assert!(relay.streams.is_empty());
        }
        relay.stop(&mut a);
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
