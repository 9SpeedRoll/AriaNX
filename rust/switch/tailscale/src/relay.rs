//! One exclusive GameStream route. Both local transports are loopback-only.
use artemis_remote::ports::{Mapping, Protocol};
use std::{
    io::{self, Read, Write},
    net::{Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream, UdpSocket},
    time::{Duration, Instant},
};
use tsnx_core::netstack::{NetError, Netstack, SockId};
mod batch;
mod rtsp;
mod video;

// Bounded metadata only. Never retain URLs, certificates or PINs.
static TRACE: std::sync::Mutex<std::collections::VecDeque<String>> =
    std::sync::Mutex::new(std::collections::VecDeque::new());

pub fn take_tcp_trace() -> std::collections::VecDeque<String> {
    TRACE
        .try_lock()
        .map(|mut q| std::mem::take(&mut *q))
        .unwrap_or_default()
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
                self.overlay,
                self.port,
                event,
                self.opened.elapsed().as_millis(),
                self.sent,
                self.received,
                self.local_eof,
                self.remote_eof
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
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                    ) => {}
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
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                    ) => {}
                Err(_) => return false,
            }
        }
        !(self.local_eof && self.remote_eof)
    }
}

enum Listener {
    Tcp(TcpListener, rtsp::Port),
    Udp {
        video: video::Port,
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
    wake: Option<std::sync::Arc<dyn crate::lane::Signal>>,
}
impl Relay {
    pub fn new(host: Ipv4Addr) -> Self {
        Self {
            wake: None,
            host,
            stats: Default::default(),
            listeners: Vec::new(),
            streams: Vec::new(),
            buf: vec![0; 65536 + batch::EXTRA],
        }
    }
    /// Set before binding. Ports keep the signal for their ENet clients.
    pub fn with_wake(mut self, wake: Option<std::sync::Arc<dyn crate::lane::Signal>>) -> Self {
        self.wake = wake;
        self
    }

    /// Hand queued ENet packets to the virtual stack without socket calls.
    pub fn send_control(&mut self, net: &mut Netstack) -> bool {
        let mut sent = false;
        for (mapping, listener) in &self.listeners {
            if let Listener::Udp { video, overlay, .. } = listener {
                if let Some(q) = video.control() {
                    let remote = (self.host, mapping.remote).into();
                    sent |= q.upstream(net, *overlay, remote, &mut self.buf, &mut self.stats);
                }
            }
        }
        sent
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
                        Ok(Listener::Tcp(listener, rtsp::Port::register(m.local)))
                    }
                    Protocol::Udp => {
                        let socket = UdpSocket::bind(addr)?;
                        socket.set_nonblocking(true)?;
                        let overlay = net.udp_bind(0).map_err(|_| io::ErrorKind::AddrInUse)?;
                        Ok(Listener::Udp {
                            video: video::Port::with_wake(m.local, self.wake.clone()),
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
        for (mapping, listener) in self.listeners.drain(start..) {
            match listener {
                Listener::Udp { overlay, video, .. } => {
                    if let Some(q) = video.stop_control() {
                        let remote = (self.host, mapping.remote).into();
                        q.upstream(net, overlay, remote, &mut self.buf, &mut self.stats);
                    }
                    net.close(overlay);
                }
                Listener::Tcp(_, mut port) => port.stop(net),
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
    #[cfg(target_os = "horizon")]
    fn listener_mask(&self, skip: u32) -> Option<u32> {
        use std::os::fd::AsRawFd;
        extern "C" {
            fn artemis_tsnx_listener_mask(fds: *const i32, count: usize) -> i64;
        }
        let mut fds = [0; 32];
        if !(2..=fds.len()).contains(&self.listeners.len()) {
            return None;
        }
        let mut count = 0;
        for (i, (_, listener)) in self.listeners.iter().enumerate() {
            if skip & (1 << i) != 0 {
                continue;
            }
            fds[count] = match listener {
                Listener::Tcp(socket, _) => socket.as_raw_fd(),
                Listener::Udp { socket, .. } => socket.as_raw_fd(),
            };
            count += 1;
        }
        if count == 0 {
            return Some(0);
        }
        // SAFETY: descriptors and their owners stay live for the zero-timeout poll.
        let bits = unsafe { artemis_tsnx_listener_mask(fds.as_ptr(), count) };
        Some(expand_mask(
            u32::try_from(bits).ok()?,
            skip,
            self.listeners.len(),
        ))
    }

    // No loopback IPC or speculative socket reads between direct batches.
    // Only drain negotiated ports with a live, matching reader.
    pub(super) fn deliver_datagrams(&mut self, net: &mut Netstack) {
        for (mapping, listener) in &self.listeners {
            let Listener::Udp {
                video,
                overlay,
                client,
                ..
            } = listener
            else {
                continue;
            };
            if !net.readiness(*overlay).readable {
                continue;
            }
            if let Some(q) = video
                .native()
                .or_else(|| video.receiver(client.as_ref()?.port()))
            {
                q.drain(
                    net,
                    *overlay,
                    (self.host, mapping.remote).into(),
                    &mut self.buf,
                    &mut self.stats,
                );
            }
        }
    }

    pub fn pump(&mut self, net: &mut Netstack) -> bool {
        let mut sent = false;
        let mut skip = 0u32;
        for (i, (m, listener)) in self.listeners.iter().enumerate() {
            if let Listener::Udp { video, overlay, .. } = listener {
                if let Some(q) = video.sender() {
                    skip |= 1 << i;
                    let remote = (self.host, m.remote).into();
                    sent |= q.upstream(net, *overlay, remote, &mut self.buf, &mut self.stats);
                    if net.readiness(*overlay).readable {
                        q.drain(net, *overlay, remote, &mut self.buf, &mut self.stats);
                    }
                }
            }
        }
        #[cfg(target_os = "horizon")]
        let mask = self.listener_mask(skip);
        #[cfg(not(target_os = "horizon"))]
        let mask = None;
        self.pump_remaining(net, mask, skip);
        sent
    }

    #[cfg(test)]
    fn pump_ready(&mut self, net: &mut Netstack, mask: Option<u32>) {
        self.pump_remaining(net, mask, 0);
    }

    fn pump_remaining(&mut self, net: &mut Netstack, mask: Option<u32>, skip: u32) {
        for (index, (m, listener)) in self.listeners.iter_mut().enumerate() {
            if skip & (1 << index) != 0 {
                continue;
            }
            let ready = mask.map(|bits| bits & (1 << index) != 0);
            let remote = SocketAddr::from((self.host, m.remote));
            match listener {
                Listener::Tcp(server, port) => {
                    port.pump(net, remote, &mut self.buf[..16384]);
                    if self.streams.len() >= 16
                        || !ready.unwrap_or_else(|| readable(server) == Ok(true))
                    {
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
                    video,
                    socket,
                    overlay,
                    client,
                } => {
                    // The mask describes only the first read. Recheck for
                    // each subsequent datagram. Always drain overlay replies.
                    for read in 0..64 {
                        let can_read = match (read, ready) {
                            (0, Some(value)) => value,
                            _ => readable(socket) == Ok(true),
                        };
                        if !can_read {
                            break;
                        }
                        match socket.recv_from(&mut self.buf[..65536]) {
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
                        if !net.readiness(*overlay).readable {
                            continue;
                        }
                        if let Some(q) = video.receiver(dst.port()) {
                            q.drain(net, *overlay, remote, &mut self.buf, &mut self.stats);
                            continue;
                        }
                        // Drain queued overlay traffic, including relay traffic
                        // that did not pass through the direct socket.
                        let mut out = batch::Batch::default();
                        let send = |bytes: &mut [u8], lengths: &[u32]| {
                            batch::send(socket, dst, bytes, lengths)
                        };
                        for i in 0..crate::udp::DRAIN {
                            let (n, src, queued) =
                                match net.udp_recv_timed(*overlay, out.space(&mut self.buf)) {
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
                            } else if out.push(n, queued) || self.stats.counters.send_disabled {
                                out.flush(&mut self.buf, &mut self.stats, send);
                            }
                        }
                        out.flush(&mut self.buf, &mut self.stats, send);
                    }
                }
            }
        }
        self.streams.retain_mut(|s| {
            if s.pump(net, &mut self.buf[..16384]) {
                true
            } else {
                s.trace("closed");
                if s.local_eof && s.remote_eof {
                    net.close(s.overlay);
                } else {
                    // A failed or timed-out relay has no remaining reply to deliver.
                    net.abort(s.overlay);
                }
                false
            }
        });
    }
}

#[cfg(any(test, target_os = "horizon"))]
fn expand_mask(mut bits: u32, skip: u32, count: usize) -> u32 {
    let mut mask = 0;
    for i in 0..count {
        if skip & (1 << i) == 0 {
            mask |= (bits & 1) << i;
            bits >>= 1;
        }
    }
    mask
}

#[cfg(test)]
mod tests {
    use super::*;
    mod native;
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
    #[ignore = "set ARIA_RTP_TRACE to a two-column file of 90 kHz RTP timestamps and data packet counts"]
    fn udp_trace_replay() {
        let text = std::fs::read_to_string(std::env::var("ARIA_RTP_TRACE").unwrap()).unwrap();
        let frames: Vec<(u64, usize)> = text
            .lines()
            .map(|line| {
                let (t, n) = line.split_once(' ').unwrap();
                (t.parse().unwrap(), n.parse().unwrap())
            })
            .collect();
        for mode in ["trace", "steady", "stall"] {
            for saved in [0, 175, 300] {
                let mut net = stack(2);
                crate::udp::configure(&mut net);
                let id = net.udp_bind(5001).unwrap();
                let packet = datagram(5001);
                let mut stats = crate::udp::Stats::default();
                let mut buf = vec![0; 65536 + batch::EXTRA];
                let mut out = batch::Batch::default();
                let mut now = 0;
                let mut ages = Vec::new();
                let mut times = Vec::new();
                let mut calls = 0;
                for (i, &(t, n)) in frames.iter().enumerate() {
                    let (at, count) = if mode == "trace" {
                        ((t - frames[0].0) * 100 / 9, n)
                    } else {
                        (i as u64 * 1_000_000 / 60, 24)
                    };
                    now = now.max(at);
                    if mode == "stall" && i % 60 == 30 {
                        now += 20_000;
                    }
                    // Test 13 busy intervals averaged ~653 us/packet, of which
                    // ~352 us was relay wall time. Vary only the assumed
                    // amortizable share. This is a virtual clock, not libnx.
                    let mut send = |bytes: &mut [u8], lengths: &[u32]| {
                        assert_eq!(bytes.len(), 1024 * lengths.len());
                        assert!(bytes.iter().all(|&x| x == 7));
                        calls += 1;
                        now += (653 - saved) * lengths.len() as u64 + saved;
                        lengths.len() as i32
                    };
                    for k in 0..count {
                        net.inject(packet.clone());
                        let (size, _, queued) =
                            net.udp_recv_timed(id, out.space(&mut buf)).unwrap();
                        if out.push(size, queued) || saved == 0 || k + 1 == count {
                            out.flush(&mut buf, &mut stats, &mut send);
                        }
                    }
                    times.push(now);
                    ages.push(now - at);
                }
                let summarize = |mut v: Vec<u64>| {
                    v.sort_unstable();
                    (
                        v.iter().sum::<u64>() / v.len() as u64,
                        v[(v.len() * 99).div_ceil(100) - 1],
                    )
                };
                assert_eq!(stats.counters.forward_errors, 0);
                assert_eq!(net.buffer_usage(), 0);
                println!(
                    "{mode} saved={saved} packets={} calls={calls} latency={:?} interval={:?}",
                    stats.counters.forwarded,
                    summarize(ages),
                    summarize(times.windows(2).map(|v| v[1] - v[0]).collect())
                );
            }
        }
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
                video: video::Port::register(5001),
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
    fn video_reaches_reader_before_control_poll_without_stealing_audio() {
        let mut net = stack(2);
        crate::udp::configure(&mut net);
        let mut relay = Relay::new(Ipv4Addr::new(127, 0, 0, 3));
        let mut clients = Vec::new();
        for port in [5021, 5022] {
            let client = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            client.set_nonblocking(true).unwrap();
            let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            socket.set_nonblocking(true).unwrap();
            client
                .send_to(b"ping", socket.local_addr().unwrap())
                .unwrap();
            relay.listeners.push((
                Mapping {
                    protocol: Protocol::Udp,
                    local: port,
                    remote: port,
                },
                Listener::Udp {
                    video: video::Port::register(port),
                    socket,
                    overlay: net.udp_bind(port).unwrap(),
                    client: None,
                },
            ));
            clients.push(client);
        }
        let q = video::tsnx_video_open(5021, clients[0].local_addr().unwrap().port());
        assert!(!q.is_null());
        relay.pump_ready(&mut net, Some(2));
        assert!(matches!(
            relay.listeners[0].1,
            Listener::Udp { client: None, .. }
        ));
        assert!(matches!(
            relay.listeners[1].1,
            Listener::Udp {
                client: Some(_),
                ..
            }
        ));
        relay.pump_ready(&mut net, Some(1));
        net.inject(datagram(5022));
        let video = datagram(5021);
        let mut buf = [0; 1024];
        for batch in [16, 16, 16, 1] {
            for _ in 0..batch {
                net.inject(video.clone());
            }
            relay.deliver_datagrams(&mut net);
            for _ in 0..batch {
                // SAFETY: sole reader with a valid handle until close below.
                assert_eq!(
                    unsafe { video::tsnx_video_read(q, buf.as_mut_ptr(), 1024, 0) },
                    1024
                );
                assert_eq!(buf, [7; 1024]);
            }
            assert_eq!(
                unsafe { video::tsnx_video_read(q, buf.as_mut_ptr(), 1024, 0) },
                0
            );
        }
        assert_eq!(relay.stats.counters.forwarded, 49);
        assert_eq!(
            clients[1].recv(&mut buf).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        relay.pump_ready(&mut net, Some(0));
        assert_eq!(clients[1].recv(&mut buf).unwrap(), 1024);
        assert_eq!(relay.stats.counters.forwarded, 50);
        // SAFETY: release the only reader handle once.
        unsafe { video::tsnx_video_close(q) };
    }

    #[test]
    fn virtual_udp_round_trip_and_release() {
        udp_round_trip(false);
        udp_round_trip(true);
    }

    fn udp_round_trip(use_inbox: bool) {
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
        let inbox = use_inbox.then(|| {
            let q = video::tsnx_video_open(port, local.local_addr().unwrap().port());
            assert!(!q.is_null());
            q
        });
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
        let n = if let Some(q) = inbox {
            // SAFETY: fresh receiver handle, valid storage, single close.
            let n = unsafe {
                let n = video::tsnx_video_read(q, buf.as_mut_ptr(), buf.len() as i32, 50);
                video::tsnx_video_close(q);
                n
            };
            assert_eq!(n, 5);
            local.set_nonblocking(true).unwrap();
            assert_eq!(
                local.recv(&mut [0; 16]).unwrap_err().kind(),
                io::ErrorKind::WouldBlock
            );
            n as usize
        } else {
            local.recv(&mut buf).unwrap()
        };
        assert_eq!(&buf[..n], b"reply");
        let report = relay.stats.snapshot(&mut a);
        assert_eq!(report.video_queued, u64::from(use_inbox));
        assert_eq!(report.forwarded, 1);
        assert_eq!(report.age.unwrap().samples, 1);
        assert!(relay.stats.snapshot(&mut a).age.is_none());
        relay.stop(&mut a);
        assert!(UdpSocket::bind((Ipv4Addr::LOCALHOST, port)).is_ok());
    }
    #[test]
    fn unreachable_peer_releases_closing_buffers_without_disturbing_live_sockets() {
        let (mut a, mut b) = (stack(2), stack(3));
        crate::udp::configure(&mut a);
        let peer = SocketAddr::from(([127, 0, 0, 3], 47989));
        let listener = b.tcp_listen(peer.port(), 4).unwrap();
        let live = a.tcp_connect(peer).unwrap();
        for t in 1..=20 {
            exchange(&mut a, &mut b, t);
        }
        let _live_peer = b.tcp_accept(listener).unwrap();
        let baseline = a.buffer_usage();
        assert!(baseline > 0);
        let lost = a.tcp_connect(peer).unwrap();
        for t in 21..=40 {
            exchange(&mut a, &mut b, t);
        }
        let _lost_peer = b.tcp_accept(listener).unwrap();
        a.close(lost);
        // No more packets arrive from the peer, including the FIN acknowledgement.
        a.poll(Tick::from_millis(1040));
        assert!(a.buffer_usage() > baseline);
        // 1.6.0 allows outstanding sends up to 60 s, then 2 s to emit RST.
        a.poll(Tick::from_millis(60040));
        a.poll(Tick::from_millis(62040));
        assert_eq!(a.tcp_stats().closing, 0);
        assert_eq!(a.buffer_usage(), baseline);
        assert_eq!(a.send(live, b"still open"), Ok(10));
    }

    #[test]
    fn back_to_back_tcp_requests_keep_the_final_reply_after_fin() {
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
        let server = b.tcp_listen(port, 4).unwrap();
        let mut tick = 0;
        for value in 1..=8 {
            let mut local = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
            local
                .set_read_timeout(Some(Duration::from_secs(1)))
                .unwrap();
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
