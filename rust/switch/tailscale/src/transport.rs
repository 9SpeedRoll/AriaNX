//! Nonblocking transport for engine work. DNS and TCP connect run off the
//! engine thread so a stalled DERP region cannot block an existing stream.
#[cfg(target_os = "horizon")]
use std::os::fd::AsRawFd;
use std::{
    collections::{HashMap, VecDeque},
    io::{self, Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpStream, ToSocketAddrs, UdpSocket},
    sync::mpsc::{self, Receiver, TryRecvError},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};
use tsnx_core::{
    engine::{Engine, Io},
    time::Instant as Tick,
};

// Limit work between control/command checks, independently of video delivery.
const DIRECT_LIMIT: usize = 48;
const VIDEO_BATCH: usize = 16; // matches artemis_tsnx_batch in udp.c

enum Receive<'a> {
    Packet(SocketAddr, &'a [u8]),
    VideoReady,
}

#[cfg(any(test, target_os = "horizon"))]
fn datagram(slot: &[u8]) -> Option<(SocketAddr, &[u8])> {
    let ip = Ipv4Addr::new(slot[0], slot[1], slot[2], slot[3]);
    let port = u16::from_be_bytes([slot[4], slot[5]]);
    let len = usize::from(u16::from_ne_bytes([slot[6], slot[7]]));
    Some((SocketAddr::from((ip, port)), slot.get(8..8 + len)?))
}
#[cfg(target_os = "horizon")]
#[path = "ssl.rs"]
mod ssl;

struct Stream {
    #[cfg(target_os = "horizon")]
    tls: Option<ssl::Connection>,
    socket: TcpStream,
    ready: bool,
    outgoing: VecDeque<u8>,
}
impl Stream {
    fn new(socket: TcpStream, tls: Option<String>) -> io::Result<Self> {
        socket.set_nonblocking(true)?;
        socket.set_nodelay(true)?;
        #[cfg(target_os = "horizon")]
        let tls = tls
            .map(|name| ssl::Connection::open(&socket, &name))
            .transpose()?;
        #[cfg(not(target_os = "horizon"))]
        if tls.is_some() {
            return Err(io::ErrorKind::Unsupported.into());
        }
        Ok(Self {
            #[cfg(target_os = "horizon")]
            tls,
            socket,
            ready: false,
            outgoing: VecDeque::new(),
        })
    }
    fn pump(&mut self, id: u32, engine: &mut Engine, t: Tick, buf: &mut [u8]) -> io::Result<()> {
        if !self.ready {
            #[cfg(target_os = "horizon")]
            if let Some(tls) = &mut self.tls {
                if !tls.handshake()? {
                    return Ok(());
                }
            }
            self.ready = true;
            engine.handle_connected(id, t);
        }
        if !self.outgoing.is_empty() {
            let data = self.outgoing.as_slices().0;
            #[cfg(target_os = "horizon")]
            let result = match &mut self.tls {
                Some(tls) => tls.write(data),
                None => self.socket.write(data),
            };
            #[cfg(not(target_os = "horizon"))]
            let result = self.socket.write(data);
            match result {
                Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                Ok(n) => {
                    self.outgoing.drain(..n);
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                Err(e) => return Err(e),
            }
        }
        for _ in 0..16 {
            #[cfg(target_os = "horizon")]
            let result = match &mut self.tls {
                Some(tls) => tls.read(buf),
                None => self.socket.read(buf),
            };
            #[cfg(not(target_os = "horizon"))]
            let result = self.socket.read(buf);
            match result {
                Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
                Ok(n) => engine.handle_data(id, &buf[..n], t),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }
}

struct Connecting {
    started: Instant,
    result: Receiver<io::Result<TcpStream>>,
    tls: Option<String>,
    canceled: Arc<AtomicBool>,
}
impl Drop for Connecting {
    fn drop(&mut self) {
        self.canceled.store(true, Ordering::Release);
    }
}
impl Connecting {
    fn dial(
        host: String,
        port: u16,
        tls: Option<String>,
        jobs: &mut Vec<JoinHandle<()>>,
    ) -> io::Result<Self> {
        let (tx, result) = mpsc::channel();
        let canceled = Arc::new(AtomicBool::new(false));
        let stop = Arc::clone(&canceled);
        let job = std::thread::Builder::new()
            .stack_size(256 * 1024)
            .spawn(move || {
                let connect = || {
                    let addr = (host.as_str(), port)
                        .to_socket_addrs()?
                        .find(|a| a.is_ipv4())
                        .ok_or(io::ErrorKind::AddrNotAvailable)?;
                    if stop.load(Ordering::Acquire) {
                        return Err(io::ErrorKind::Interrupted.into());
                    }
                    TcpStream::connect_timeout(&addr, Duration::from_secs(5))
                };
                let _ = tx.send(connect());
            })?;
        jobs.push(job);
        Ok(Self {
            canceled,
            started: Instant::now(),
            result,
            tls,
        })
    }
}

#[cfg(target_os = "horizon")]
fn receive_buffer(socket: &UdpSocket) -> Option<u32> {
    extern "C" {
        fn artemis_tsnx_rcvbuf(fd: i32) -> i32;
    }
    // SAFETY: The bound socket owns this descriptor throughout the call.
    u32::try_from(unsafe { artemis_tsnx_rcvbuf(socket.as_raw_fd()) })
        .ok()
        .filter(|&n| n > 0)
}

/// Take encrypted IPv4 datagrams that can go out now. Keep relay, TCP and dial
/// work in order for the worker, which owns those connections.
pub(crate) fn take_datagrams(
    e: &mut Engine,
    deferred: &mut VecDeque<Io>,
) -> Vec<(SocketAddr, Vec<u8>)> {
    let mut datagrams = Vec::new();
    while let Some(io) = e.poll_io() {
        match io {
            Io::SendUdp { dst, data } if dst.is_ipv4() => datagrams.push((dst, data)),
            io => deferred.push_back(io),
        }
    }
    datagrams
}

/// Returns the number of datagrams the socket refused.
pub(crate) fn send_datagrams(socket: &UdpSocket, datagrams: Vec<(SocketAddr, Vec<u8>)>) -> u64 {
    datagrams
        .iter()
        .filter(|(dst, data)| !matches!(socket.send_to(data, dst), Ok(n) if n == data.len()))
        .count() as u64
}

/// Share the worker's core preference. Only one of the two runs the engine.
#[cfg(target_os = "horizon")]
pub(crate) fn prefer_worker_core() -> u32 {
    extern "C" {
        fn artemis_tsnx_worker_cores() -> u32;
    }
    // SAFETY: this only changes the calling thread's own core mask.
    unsafe { artemis_tsnx_worker_cores() }
}

pub(crate) struct Network {
    pub(crate) timing: bool,
    poll_timed_out: bool,
    pub(crate) stages: crate::udp::Stages,
    pub(crate) worker_cores: u32,
    pub(crate) outer_packets: u64,
    pub(crate) batch_calls: u64,
    pub(crate) batched_packets: u64,
    pub(crate) batch_disabled: bool,
    #[cfg(any(test, target_os = "horizon"))]
    batch_misses: u8,
    #[cfg(all(test, not(target_os = "horizon")))]
    pub(crate) test_batch: Option<fn(&UdpSocket, &mut [u8]) -> i32>,
    #[cfg(all(test, not(target_os = "horizon")))]
    pub(crate) test_poll: Option<fn(&UdpSocket) -> i32>,
    #[cfg(all(test, not(target_os = "horizon")))]
    pub(crate) test_control_after_turn: bool,
    /// Control datagrams sent between receive batches, then by the sender.
    #[cfg(all(test, not(target_os = "horizon")))]
    pub(crate) test_early_sends: Arc<[std::sync::atomic::AtomicUsize; 2]>,
    pub(crate) outer_full: u64,
    pub(crate) rcvbuf: Option<u32>,
    pub(crate) udp_send_errors: u64,
    pub(crate) udp_recv_errors: u64,
    jobs: Vec<JoinHandle<()>>,
    pending: HashMap<u32, Connecting>,
    streams: HashMap<u32, Stream>,
    udp: Option<Arc<UdpSocket>>,
    /// Engine I/O taken out of order by the control sender. Runs first.
    pub(crate) deferred: VecDeque<Io>,
    buf: Vec<u8>,
    // Must drop after all TLS connections.
    #[cfg(target_os = "horizon")]
    _context: ssl::Context,
}
impl Drop for Network {
    fn drop(&mut self) {
        // Socket services can be torn down immediately after provider.stop().
        self.pending.clear();
        self.streams.clear();
        for job in self.jobs.drain(..) {
            let _ = job.join();
        }
    }
}
impl Network {
    pub fn direct_enabled(&self) -> bool {
        self.udp.is_some()
    }
    pub fn direct_socket(&self) -> Option<Arc<UdpSocket>> {
        self.udp.clone()
    }
    #[cfg(target_os = "horizon")]
    fn interface_ip(&self) -> Option<Ipv4Addr> {
        extern "C" {
            fn artemis_network(ip: *mut u8, mask: *mut u8) -> bool;
        }
        let mut ip = [0; 4];
        let mut mask = [0; 4];
        // SAFETY: the client's libnx shim writes two four-byte arrays.
        unsafe { artemis_network(ip.as_mut_ptr(), mask.as_mut_ptr()) }.then(|| Ipv4Addr::from(ip))
    }

    #[cfg(not(target_os = "horizon"))]
    fn interface_ip(&self) -> Option<Ipv4Addr> {
        self.streams
            .values()
            .find_map(|s| match s.socket.local_addr().ok()? {
                SocketAddr::V4(addr) => Some(*addr.ip()),
                _ => None,
            })
    }

    pub fn advertise(&mut self, e: &mut Engine, online: bool, t: Tick) {
        // Startup and link changes only. A failed bind must leave DERP usable.
        if online && self.udp.is_none() {
            if let Ok(socket) = Self::bind_udp() {
                #[cfg(target_os = "horizon")]
                {
                    self.rcvbuf = receive_buffer(&socket);
                }
                self.udp = Some(Arc::new(socket));
            }
        }
        if let Some(socket) = &self.udp {
            let ip = if online { self.interface_ip() } else { None };
            advertise_udp(e, socket, ip, t);
        }
    }

    fn bind_udp() -> io::Result<UdpSocket> {
        let socket = UdpSocket::bind(("0.0.0.0", 0))?;
        socket.set_nonblocking(true)?;
        Ok(socket)
    }

    pub fn new() -> io::Result<Self> {
        Ok(Self {
            timing: false,
            poll_timed_out: false,
            stages: crate::udp::Stages::default(),
            #[cfg(target_os = "horizon")]
            // Network is created on the dedicated provider worker.
            worker_cores: prefer_worker_core(),
            #[cfg(not(target_os = "horizon"))]
            worker_cores: 0,
            outer_packets: 0,
            batch_calls: 0,
            batched_packets: 0,
            batch_disabled: false,
            #[cfg(any(test, target_os = "horizon"))]
            batch_misses: 0,
            #[cfg(all(test, not(target_os = "horizon")))]
            test_batch: None,
            #[cfg(all(test, not(target_os = "horizon")))]
            test_poll: None,
            #[cfg(all(test, not(target_os = "horizon")))]
            test_control_after_turn: false,
            #[cfg(all(test, not(target_os = "horizon")))]
            test_early_sends: Arc::default(),
            outer_full: 0,
            rcvbuf: None,
            udp_send_errors: 0,
            udp_recv_errors: 0,
            jobs: Vec::new(),
            pending: HashMap::new(),
            streams: HashMap::new(),
            udp: None,
            deferred: VecDeque::new(),
            buf: vec![0; 65536],
            #[cfg(target_os = "horizon")]
            _context: ssl::Context::new()?,
        })
    }
    pub fn command_wait(&mut self, work_pending: bool) -> Duration {
        self.poll_timed_out = false;
        if work_pending {
            return Duration::ZERO;
        }
        #[cfg(target_os = "horizon")]
        if let Some(socket) = &self.udp {
            extern "C" {
                fn artemis_tsnx_wait_udp(fd: i32) -> i32;
            }
            // SAFETY: the nonblocking socket stays open for this bounded poll.
            // On poll errors retain the old wait rather than spinning.
            let result = unsafe { artemis_tsnx_wait_udp(socket.as_raw_fd()) };
            return self.finish_poll(result);
        }
        #[cfg(all(test, not(target_os = "horizon")))]
        if let (Some(socket), Some(poll)) = (&self.udp, self.test_poll) {
            let result = poll(socket);
            return self.finish_poll(result);
        }
        Duration::from_millis(1)
    }

    #[cfg(any(test, target_os = "horizon"))]
    fn finish_poll(&mut self, result: i32) -> Duration {
        self.poll_timed_out = result == 0;
        if result < 0 {
            Duration::from_millis(1)
        } else {
            Duration::ZERO
        }
    }

    pub fn pump(
        &mut self,
        e: &mut Engine,
        t: Tick,
        mut relay: Option<&mut crate::relay::Relay>,
    ) -> bool {
        let control = self.timing.then(crate::udp::clock_us);
        self.jobs.retain(|job| !job.is_finished());
        for _ in 0..512 {
            let Some(work) = self.deferred.pop_front().or_else(|| e.poll_io()) else {
                break;
            };
            match work {
                Io::Connect {
                    id,
                    host,
                    port,
                    tls,
                    ..
                } => {
                    if self.jobs.len() < 8 && self.streams.len() + self.pending.len() < 24 {
                        if let Ok(task) = Connecting::dial(host, port, tls, &mut self.jobs) {
                            self.pending.insert(id, task);
                            continue;
                        }
                    }
                    e.handle_closed(id, t);
                }
                Io::Send { id, data } => {
                    if let Some(s) = self.streams.get_mut(&id) {
                        if s.outgoing.len() + data.len() <= 1024 * 1024 {
                            s.outgoing.extend(data);
                        } else {
                            self.streams.remove(&id);
                            e.handle_closed(id, t);
                        }
                    }
                }
                Io::Close { id } => {
                    self.streams.remove(&id);
                    self.pending.remove(&id);
                }
                Io::SendUdp { dst, data } => {
                    if let Some(socket) = &self.udp {
                        if dst.is_ipv4()
                            && !matches!(socket.send_to(&data, dst), Ok(n) if n == data.len())
                        {
                            self.udp_send_errors += 1;
                        }
                    }
                }
            }
        }
        let dispatched = self.timing.then(crate::udp::clock_us);
        #[cfg(not(target_os = "horizon"))]
        let had_stream = !self.streams.is_empty();
        self.pending.retain(|&id, p| {
            match p.result.try_recv() {
                Err(TryRecvError::Empty) if p.started.elapsed() < Duration::from_secs(10) => {
                    return true
                }
                Ok(Ok(socket)) => {
                    if let Ok(stream) = Stream::new(socket, p.tls.take()) {
                        self.streams.insert(id, stream);
                        return false;
                    }
                }
                _ => {}
            }
            e.handle_closed(id, t);
            false
        });
        #[cfg(not(target_os = "horizon"))]
        if !had_stream && !self.streams.is_empty() {
            self.advertise(e, true, t);
        }
        let connected = self.timing.then(crate::udp::clock_us);
        self.streams.retain(|&id, s| {
            if s.pump(id, e, t, &mut self.buf).is_ok() {
                true
            } else {
                e.handle_closed(id, t);
                false
            }
        });
        if let (Some(start), Some(dispatch), Some(connect)) = (control, dispatched, connected) {
            self.stages
                .record_control(start, dispatch, connect, crate::udp::clock_us());
        }
        let outgoing = self.udp.clone();
        #[cfg(all(test, not(target_os = "horizon")))]
        let outgoing = outgoing.filter(|_| !self.test_control_after_turn);
        #[cfg(all(test, not(target_os = "horizon")))]
        let early = Arc::clone(&self.test_early_sends);
        let mut deferred = std::mem::take(&mut self.deferred);
        let mut errors = 0;
        let full = self.drain_udp(relay.is_some(), |event| match event {
            Receive::Packet(src, data) => e.handle_udp(src, data, t),
            Receive::VideoReady => {
                if let Some(r) = &mut relay {
                    r.deliver_datagrams(e.net());
                    // A full turn can spend several milliseconds in each
                    // socket read. Input must not wait for all of them.
                    if let Some(socket) = &outgoing {
                        if r.send_control(e.net()) {
                            e.flush(t);
                            let datagrams = take_datagrams(e, &mut deferred);
                            #[cfg(all(test, not(target_os = "horizon")))]
                            early[0]
                                .fetch_add(datagrams.len(), std::sync::atomic::Ordering::Relaxed);
                            errors += send_datagrams(socket, datagrams);
                        }
                    }
                }
            }
        });
        self.deferred = deferred;
        self.udp_send_errors += errors;
        full
    }

    fn drain_udp(&mut self, active: bool, mut handle: impl FnMut(Receive<'_>)) -> bool {
        // Only skip one speculative receive. A packet racing the timeout
        // makes the next poll readable. Full turns and sends bypass that poll.
        if std::mem::take(&mut self.poll_timed_out) && active {
            if self.timing {
                self.stages.idle_skipped += 1;
            }
            return false;
        }
        if let Some(socket) = &self.udp {
            let limit = if active {
                DIRECT_LIMIT
            } else {
                crate::udp::DRAIN
            };
            let mut received = 0;
            let mut published = 0;
            while received < limit {
                #[cfg(target_os = "horizon")]
                let batch = Some(read_batch as fn(&UdpSocket, &mut [u8]) -> i32);
                #[cfg(all(test, not(target_os = "horizon")))]
                let batch = self.test_batch;
                #[cfg(any(test, target_os = "horizon"))]
                if let Some(read) = batch
                    .filter(|_| active && !self.batch_disabled && limit - received >= VIDEO_BATCH)
                {
                    let start = self.timing.then(crate::udp::clock_us);
                    let n = read(socket, &mut self.buf);
                    self.stages.recv.finish(start);
                    if n > 0 && n as usize <= VIDEO_BATCH {
                        let ingest = self.timing.then(crate::udp::clock_us);
                        self.batch_calls += 1;
                        for slot in self.buf.as_chunks::<2048>().0.iter().take(n as usize) {
                            if let Some((src, data)) = datagram(slot) {
                                handle(Receive::Packet(src, data));
                                self.batched_packets += 1;
                                self.outer_packets += 1;
                            } else {
                                self.udp_recv_errors += 1;
                            }
                        }
                        // Publish before the next socket IPC. Count this in ingest
                        // so relay.calls still measures full worker turns.
                        handle(Receive::VideoReady);
                        self.stages.ingest.finish(ingest);
                        received += n as usize;
                        published = received;
                        if (n as usize) < VIDEO_BATCH {
                            break;
                        }
                        continue;
                    }
                    if n == 0 && self.batch_calls != 0 {
                        break;
                    }
                    // An unproven SDK implementation can return zero even
                    // with packets pending. Confirm using recv_from below.
                    if n < 0 {
                        self.batch_disabled = true;
                    }
                }
                let start = self.timing.then(crate::udp::clock_us);
                let packet = socket.recv_from(&mut self.buf);
                self.stages.recv.finish(start);
                let (n, src) = match packet {
                    Ok(packet) => packet,
                    Err(e) => {
                        if e.kind() != io::ErrorKind::WouldBlock {
                            self.udp_recv_errors += 1;
                        }
                        break;
                    }
                };
                #[cfg(any(test, target_os = "horizon"))]
                if batch.is_some() && active && !self.batch_disabled && self.batch_calls == 0 {
                    // Allow a packet to race the empty batch before falling back.
                    self.batch_misses += 1;
                    self.batch_disabled = self.batch_misses >= 3;
                }
                let ingest = self.timing.then(crate::udp::clock_us);
                handle(Receive::Packet(src, &self.buf[..n]));
                received += 1;
                self.outer_packets += 1;
                if active && received - published == VIDEO_BATCH {
                    handle(Receive::VideoReady);
                    published = received;
                }
                self.stages.ingest.finish(ingest);
            }
            // A short single-packet fallback run ends on WouldBlock. Don't
            // leave its tail waiting behind a control or listener poll.
            if active && received != published {
                let ingest = self.timing.then(crate::udp::clock_us);
                handle(Receive::VideoReady);
                self.stages.ingest.finish(ingest);
            }
            if received == limit {
                self.outer_full += 1;
                return true;
            }
        }
        false
    }
}

#[cfg(target_os = "horizon")]
fn read_batch(socket: &UdpSocket, buf: &mut [u8]) -> i32 {
    extern "C" {
        fn artemis_tsnx_batch(fd: i32, buf: *mut u8, size: usize) -> i32;
    }
    // SAFETY: udp.c checks capacity for 16 slots. Neither pointer nor fd escapes.
    unsafe { artemis_tsnx_batch(socket.as_raw_fd(), buf.as_mut_ptr(), buf.len()) }
}

// Direct UDP listens on all interfaces. Advertise the current LAN address
// with the actual ephemeral port, never the wildcard bind address.
pub(crate) fn advertise_udp(e: &mut Engine, socket: &UdpSocket, ip: Option<Ipv4Addr>, t: Tick) {
    let endpoint = ip
        .filter(|ip| {
            !ip.is_unspecified() && !ip.is_loopback() && !ip.is_multicast() && !ip.is_broadcast()
        })
        .zip(socket.local_addr().ok())
        .filter(|(_, addr)| addr.port() != 0)
        .map(|(ip, addr)| SocketAddr::from((ip, addr.port())));
    e.set_local_endpoints(endpoint.as_slice(), t);
}

#[cfg(all(test, not(target_os = "horizon")))]
#[path = "transport/replay.rs"]
pub(crate) mod replay;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn batch_preserves_ipv4_port_payload_and_rejects_truncation() {
        let mut slot = [0u8; 2048];
        slot[..6].copy_from_slice(&[192, 0, 2, 1, 0x12, 0x34]);
        slot[6..8].copy_from_slice(&3u16.to_ne_bytes());
        slot[8..11].copy_from_slice(b"udp");
        let (addr, data) = datagram(&slot).unwrap();
        assert_eq!(addr, SocketAddr::from(([192, 0, 2, 1], 0x1234)));
        assert_eq!(data, b"udp");
        slot[6..8].copy_from_slice(&2040u16.to_ne_bytes());
        assert_eq!(datagram(&slot).unwrap().1.len(), 2040);
        slot[6..8].copy_from_slice(&u16::MAX.to_ne_bytes());
        assert!(datagram(&slot).is_none());
    }

    #[test]
    fn full_pass_services_commands_without_sleeping() {
        let mut net = Network::new().unwrap();
        let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        socket.set_nonblocking(true).unwrap();
        let target = socket.local_addr().unwrap();
        net.udp = Some(Arc::new(socket));
        let sender = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let mut packets = Vec::new();
        for i in 0..=DIRECT_LIMIT {
            sender.send_to(&[i as u8], target).unwrap();
        }
        let mut published = Vec::new();
        let full = net.drain_udp(true, |event| match event {
            Receive::Packet(_, data) => packets.extend_from_slice(data),
            Receive::VideoReady => published.push(packets.len()),
        });
        assert_eq!(published, [16, 32, 48]);
        assert_eq!(packets.len(), DIRECT_LIMIT);
        assert!(full);
        assert_eq!(net.command_wait(full), Duration::ZERO);
        let full = net.drain_udp(true, |event| match event {
            Receive::Packet(_, data) => packets.extend_from_slice(data),
            Receive::VideoReady => published.push(packets.len()),
        });
        assert_eq!(published, [16, 32, 48, 49]);
        assert!(!net.drain_udp(true, |_| panic!("empty socket published work")));
        assert!(!full);
        assert_eq!(packets, (0..=DIRECT_LIMIT as u8).collect::<Vec<_>>());
        assert_eq!(net.outer_full, 1);
        assert_eq!(net.outer_packets, DIRECT_LIMIT as u64 + 1);
        assert_eq!(net.command_wait(full), Duration::from_millis(1));
    }
}
