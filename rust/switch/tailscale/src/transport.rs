//! Nonblocking transport for engine work. DNS and TCP connect run off the
//! engine thread so a stalled DERP region cannot block an existing stream.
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
    use std::os::fd::AsRawFd;
    extern "C" {
        fn artemis_tsnx_rcvbuf(fd: i32) -> i32;
    }
    // SAFETY: The bound socket owns this descriptor throughout the call.
    u32::try_from(unsafe { artemis_tsnx_rcvbuf(socket.as_raw_fd()) })
        .ok()
        .filter(|&n| n > 0)
}

pub(crate) struct Network {
    pub(crate) rcvbuf: Option<u32>,
    pub(crate) udp_send_errors: u64,
    pub(crate) udp_recv_errors: u64,
    jobs: Vec<JoinHandle<()>>,
    pending: HashMap<u32, Connecting>,
    streams: HashMap<u32, Stream>,
    udp: Option<UdpSocket>,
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

    pub fn advertise(&self, e: &mut Engine, online: bool, t: Tick) {
        if let Some(socket) = &self.udp {
            let ip = if online { self.interface_ip() } else { None };
            advertise_udp(e, socket, ip, t);
        }
    }

    pub fn new(direct: bool) -> io::Result<Self> {
        let udp = if direct {
            let socket = UdpSocket::bind(("0.0.0.0", 0))?;
            socket.set_nonblocking(true)?;
            Some(socket)
        } else {
            None
        };
        #[cfg(target_os = "horizon")]
        let rcvbuf = udp.as_ref().and_then(receive_buffer);
        #[cfg(not(target_os = "horizon"))]
        let rcvbuf = None;
        Ok(Self {
            rcvbuf,
            udp_send_errors: 0,
            udp_recv_errors: 0,
            jobs: Vec::new(),
            pending: HashMap::new(),
            streams: HashMap::new(),
            udp,
            buf: vec![0; 65536],
            #[cfg(target_os = "horizon")]
            _context: ssl::Context::new()?,
        })
    }
    pub fn pump(&mut self, e: &mut Engine, t: Tick) {
        self.jobs.retain(|job| !job.is_finished());
        for _ in 0..512 {
            let Some(work) = e.poll_io() else { break };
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
        self.streams.retain(|&id, s| {
            if s.pump(id, e, t, &mut self.buf).is_ok() {
                true
            } else {
                e.handle_closed(id, t);
                false
            }
        });
        if let Some(socket) = &self.udp {
            for _ in 0..crate::udp::DRAIN {
                let (n, src) = match socket.recv_from(&mut self.buf) {
                    Ok(packet) => packet,
                    Err(e) => {
                        if e.kind() != io::ErrorKind::WouldBlock {
                            self.udp_recv_errors += 1;
                        }
                        break;
                    }
                };
                e.handle_udp(src, &self.buf[..n], t);
            }
        }
    }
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
