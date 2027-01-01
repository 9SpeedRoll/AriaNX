//! One ordered, bounded exchange per USB transaction. All port numbers
//! originate in the local PC configuration. No peer-selected destinations.
use io::{ErrorKind::WouldBlock, Result};
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::sync::mpsc;
use std::time::{Duration, Instant};

pub const MAX: usize = 16_384;
const HEAD: usize = 32;
const OPEN: u8 = 1;
const DATA: u8 = 2;
const FIN: u8 = 3;
const RESET: u8 = 4;
const UDP: u8 = 5;
const MAGIC: &[u8; 8] = b"ARIALNK1";
const LOCAL: Ipv4Addr = Ipv4Addr::LOCALHOST;
const STREAMS: usize = 12;
const DATAGRAM: usize = 4096;
const QUEUE: usize = 128 * 1024;
const QUIET: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Debug, Default)]
pub struct TcpStats {
    pub accepted: u32,
    pub resets: u32,
    pub read_bytes: u32,
    pub written_bytes: u32,
    pub last_errno: i32,
    pub last_error: Option<io::ErrorKind>,
    pub last_stage: &'static str,
}
impl TcpStats {
    fn record(&mut self, stage: &'static str, e: &io::Error) {
        self.last_errno = e.raw_os_error().unwrap_or(0);
        self.last_error = Some(e.kind());
        self.last_stage = stage;
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct UdpStats {
    pub sent_datagrams: u32,
    pub send_errors: u32,
    pub send_would_block: u32,
    pub recv_errors: u32,
    pub dropped_oversized: u32,
    pub dropped_no_peer: u32,
    pub packed_datagrams: u32,
    pub stashed_datagrams: u32,
    pub batched_sends: u32,
    pub batched_datagrams: u32,
    pub video_rtp_packets: u32,
    pub video_rtp_gaps: u32,
    pub video_rcvbuf: u32,
    pub video_sndbuf: u32,
    pub max_batch: u16,
    pub last_errno: i32,
}

impl UdpStats {
    fn record_send(&mut self, result: Result<usize>) {
        match result {
            Ok(_) => self.sent_datagrams = self.sent_datagrams.wrapping_add(1),
            Err(e)
                if e.kind() == WouldBlock
                    || (cfg!(target_os = "horizon") && e.raw_os_error() == Some(11)) =>
            {
                self.send_would_block = self.send_would_block.wrapping_add(1);
                self.last_errno = e.raw_os_error().unwrap_or(0);
            }
            Err(e) => {
                self.send_errors = self.send_errors.wrapping_add(1);
                self.last_errno = e.raw_os_error().unwrap_or(0);
            }
        }
    }
    fn observe_video_rtp(&mut self, tracker: &mut RtpSeqTracker, bytes: &[u8]) {
        let (counted, missing) = tracker.observe(bytes);
        if counted > 0 {
            self.video_rtp_packets = self.video_rtp_packets.wrapping_add(counted);
            if missing > 0 {
                self.video_rtp_gaps = self.video_rtp_gaps.wrapping_add(missing);
            }
        }
    }
    pub fn drop_total(self) -> u32 {
        self.send_errors
            .wrapping_add(self.send_would_block)
            .wrapping_add(self.recv_errors)
            .wrapping_add(self.dropped_oversized)
    }
}

// 64-slot sliding sequence bitmap matching rust/switch/deps/video_loss.h.
// Tracks unencrypted GameStream/Sunshine/Apollo/Rubylight video RTP packets
// (16-byte extended RTP header + 16-byte NV_VIDEO_PACKET) without buffering.
// Requires 3 sequential packets to arm (avoiding false hits on encrypted video
// IVs) and re-locks on 3 consecutive packets from a new sequence space
// (avoiding bogus gaps or blindness across rapid <2 s stream restarts).
#[derive(Clone, Copy, Debug, Default)]
struct RtpSeqTracker {
    seen: u64,
    next: u16,
    armed: bool,
    cand_seq: u16,
    cand_run: u8,
    non_rtp_run: u8,
}

impl RtpSeqTracker {
    const LOCK_PACKETS: u8 = 3;
    const LOCK_MAX_STEP: u16 = 16;
    const RESYNC_MIN_OFFSET: u16 = 2048;

    fn reset(&mut self) {
        *self = Self::default();
    }

    fn advance_candidate(&mut self, seq: u16) -> bool {
        if self.cand_run > 0 {
            let step = seq.wrapping_sub(self.cand_seq);
            if (1..=Self::LOCK_MAX_STEP).contains(&step) {
                self.cand_seq = seq;
                self.cand_run += 1;
                return self.cand_run >= Self::LOCK_PACKETS;
            }
        }
        self.cand_seq = seq;
        self.cand_run = 1;
        false
    }

    fn observe(&mut self, bytes: &[u8]) -> (u32, u32) {
        // Ignore short pings (4 B "PING", 20 B SS_PING) without disturbing lock.
        if bytes.len() < 32 {
            return (0, 0);
        }
        if bytes[0] != 0x90 || bytes[1] != 0 {
            // Encrypted video (ENC_VIDEO_HEADER) or non-RTP payload.
            self.cand_run = 0;
            if self.armed {
                self.non_rtp_run = self.non_rtp_run.saturating_add(1);
                if self.non_rtp_run >= 8 {
                    self.reset();
                }
            }
            return (0, 0);
        }
        self.non_rtp_run = 0;
        let seq = u16::from_be_bytes([bytes[2], bytes[3]]);
        if !self.armed {
            if self.advance_candidate(seq) {
                self.armed = true;
                self.seen = 0;
                self.next = seq.wrapping_add(1);
                self.cand_run = 0;
                return (u32::from(Self::LOCK_PACKETS), 0);
            }
            return (0, 0);
        }
        let offset = seq.wrapping_sub(self.next);
        if offset >= Self::RESYNC_MIN_OFFSET {
            // Either a late/stale packet or a new stream's random 16-bit base.
            // Re-lock cleanly if 3 consecutive packets advance from the new base.
            if self.advance_candidate(seq) {
                self.seen = 0;
                self.next = seq.wrapping_add(1);
                self.cand_run = 0;
            }
            return (1, 0);
        }
        self.cand_run = 0;
        let mut missing = 0u32;
        let mut off = offset as u32;
        if off >= 64 {
            let advance = off - 63;
            let (retained, expired) = if advance >= 64 {
                (0u64, self.seen)
            } else {
                (self.seen >> advance, self.seen & ((1u64 << advance) - 1))
            };
            missing = advance.saturating_sub(expired.count_ones());
            self.seen = retained;
            self.next = self.next.wrapping_add(advance as u16);
            off = 63;
        }
        self.seen |= 1u64 << off;
        while self.seen & 1 != 0 {
            self.next = self.next.wrapping_add(1);
            self.seen >>= 1;
        }
        (1, missing)
    }
}

#[cfg(windows)]
fn set_sock_buf(socket: &UdpSocket, optname: i32, bytes: i32) -> bool {
    use std::os::windows::io::AsRawSocket;
    #[link(name = "ws2_32")]
    extern "system" {
        fn setsockopt(
            s: std::os::windows::io::RawSocket,
            level: i32,
            optname: i32,
            optval: *const i8,
            optlen: i32,
        ) -> i32;
    }
    const SOL_SOCKET: i32 = 0xffff;
    unsafe {
        setsockopt(
            socket.as_raw_socket(),
            SOL_SOCKET,
            optname,
            (&bytes as *const i32).cast(),
            std::mem::size_of::<i32>() as i32,
        ) == 0
    }
}

#[cfg(windows)]
fn get_sock_buf(socket: &UdpSocket, optname: i32) -> u32 {
    use std::os::windows::io::AsRawSocket;
    #[link(name = "ws2_32")]
    extern "system" {
        fn getsockopt(
            s: std::os::windows::io::RawSocket,
            level: i32,
            optname: i32,
            optval: *mut i8,
            optlen: *mut i32,
        ) -> i32;
    }
    const SOL_SOCKET: i32 = 0xffff;
    let mut val: i32 = 0;
    let mut len: i32 = std::mem::size_of::<i32>() as i32;
    let ok = unsafe {
        getsockopt(
            socket.as_raw_socket(),
            SOL_SOCKET,
            optname,
            (&mut val as *mut i32).cast(),
            &mut len,
        ) == 0
    };
    if ok && val > 0 {
        val as u32
    } else {
        0
    }
}

fn read_sock_bufs(socket: &UdpSocket) -> (u32, u32) {
    #[cfg(windows)]
    {
        const SO_SNDBUF: i32 = 0x1001;
        const SO_RCVBUF: i32 = 0x1002;
        (
            get_sock_buf(socket, SO_RCVBUF),
            get_sock_buf(socket, SO_SNDBUF),
        )
    }
    #[cfg(target_os = "horizon")]
    {
        use std::os::fd::AsRawFd;
        extern "C" {
            fn artemis_usb_sockbuf(fd: i32, send_buf: i32) -> u32;
        }
        let fd = socket.as_raw_fd();
        // SAFETY: fd is a live UdpSocket owned by the caller.
        unsafe { (artemis_usb_sockbuf(fd, 0), artemis_usb_sockbuf(fd, 1)) }
    }
    #[cfg(not(any(windows, target_os = "horizon")))]
    {
        let _ = socket;
        (0, 0)
    }
}

// Best-effort socket buffer sizing. Never fail relay setup if an OS clamps
// or rejects a larger reservation. On Horizon/Switch, leave the fixed BSD
// pool (`sb_efficiency = 8`) to Moonlight's VideoRecv SO_RCVBUF instead of
// reserving a 256 KiB SO_SNDBUF on the sender side. Returns actual granted
// `(SO_RCVBUF, SO_SNDBUF)` bytes when queryable.
fn tune_udp_socket(socket: &UdpSocket, is_video: bool, device: bool) -> (u32, u32) {
    #[cfg(windows)]
    {
        const SO_SNDBUF: i32 = 0x1001;
        const SO_RCVBUF: i32 = 0x1002;
        let (rcv, snd) = match (device, is_video) {
            (false, true) => (2 * 1024 * 1024, 256 * 1024),
            (false, false) => (256 * 1024, 256 * 1024),
            (true, true) => (256 * 1024, 2 * 1024 * 1024),
            (true, false) => (256 * 1024, 256 * 1024),
        };
        if !set_sock_buf(socket, SO_RCVBUF, rcv) && rcv > 512 * 1024 {
            let _ = set_sock_buf(socket, SO_RCVBUF, 512 * 1024);
        }
        if !set_sock_buf(socket, SO_SNDBUF, snd) && snd > 512 * 1024 {
            let _ = set_sock_buf(socket, SO_SNDBUF, 512 * 1024);
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (is_video, device);
    }
    read_sock_bufs(socket)
}

const SENDMMSG_MAX: usize = 16;

#[cfg(target_os = "horizon")]
fn platform_sendmmsg(socket: &UdpSocket, port: u16, batch: &[&[u8]]) -> i32 {
    use std::os::fd::AsRawFd;
    extern "C" {
        fn artemis_usb_sendmmsg(
            fd: i32,
            port: u16,
            ptrs: *const *const u8,
            lens: *const usize,
            count: usize,
        ) -> i32;
    }
    if batch.len() < 2 || batch.len() > SENDMMSG_MAX {
        return -1;
    }
    let mut ptrs = [std::ptr::null::<u8>(); SENDMMSG_MAX];
    let mut lens = [0usize; SENDMMSG_MAX];
    for (i, &pkt) in batch.iter().enumerate() {
        ptrs[i] = pkt.as_ptr();
        lens[i] = pkt.len();
    }
    // SAFETY: fd is live and ptrs/lens borrow batch slices for the duration of this call.
    unsafe {
        artemis_usb_sendmmsg(
            socket.as_raw_fd(),
            port,
            ptrs.as_ptr(),
            lens.as_ptr(),
            batch.len(),
        )
    }
}

#[cfg(not(target_os = "horizon"))]
fn platform_sendmmsg(_socket: &UdpSocket, _port: u16, _batch: &[&[u8]]) -> i32 {
    -1
}

fn send_udp_batch_with(
    socket: &UdpSocket,
    addr: SocketAddr,
    batch: &[&[u8]],
    stats: &mut UdpStats,
    mut batch_send: impl FnMut(&UdpSocket, u16, &[&[u8]]) -> i32,
) {
    let accepted = match addr {
        SocketAddr::V4(v4) if *v4.ip() == LOCAL && batch.len() >= 2 => {
            let n = batch_send(socket, v4.port(), batch);
            if n > 0 && (n as usize) <= batch.len() {
                let accepted = n as usize;
                stats.sent_datagrams = stats.sent_datagrams.wrapping_add(accepted as u32);
                stats.batched_sends = stats.batched_sends.wrapping_add(1);
                stats.batched_datagrams = stats.batched_datagrams.wrapping_add(accepted as u32);
                accepted
            } else {
                0
            }
        }
        _ => 0,
    };
    for &bytes in &batch[accepted..] {
        stats.record_send(socket.send_to(bytes, addr));
    }
}

fn transient(error: &io::Error) -> bool {
    // libnx uses newlib sys/errno.h (EINTR=4, EAGAIN=EWOULDBLOCK=11).
    matches!(error.kind(), WouldBlock | io::ErrorKind::Interrupted)
        || cfg!(target_os = "horizon") && matches!(error.raw_os_error(), Some(4 | 11))
}

fn accept_result(
    result: Result<(TcpStream, SocketAddr)>,
) -> Result<Option<(TcpStream, SocketAddr)>> {
    match result {
        Ok(pair) => Ok(Some(pair)),
        Err(e) if transient(&e) || e.kind() == io::ErrorKind::ConnectionAborted => Ok(None),
        Err(e) => Err(e),
    }
}

// Match the Tailscale relay's Horizon workaround. Even a nonblocking
// accept/recv can stall libnx. Poll all sockets in a single BSD request, and
// use WSAPoll on Windows (both production and tests) so TCP readiness checks
// and video burst reserves reflect actual socket readability.
#[cfg(any(target_os = "horizon", windows))]
mod readiness {
    use super::*;
    #[cfg(target_os = "horizon")]
    use std::os::fd::{AsRawFd, RawFd as Fd};
    #[cfg(windows)]
    use std::os::windows::io::{AsRawSocket, RawSocket as Fd};

    // libnx poll.h. WSAPoll uses a SOCKET and POLLRDNORM.
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct Entry {
        fd: Fd,
        events: i16,
        revents: i16,
    }
    #[cfg(target_os = "horizon")]
    const INPUT: i16 = 1;
    #[cfg(windows)]
    const INPUT: i16 = 0x100;
    #[cfg(target_os = "horizon")]
    const HANGUP: i16 = 0x10;
    #[cfg(windows)]
    const HANGUP: i16 = 0x02;

    #[cfg(target_os = "horizon")]
    fn fd(s: &impl AsRawFd) -> Fd {
        s.as_raw_fd()
    }
    #[cfg(windows)]
    fn fd(s: &impl AsRawSocket) -> Fd {
        s.as_raw_socket()
    }
    const LANES: usize = 3;
    const TCP: usize = LANES + 6;
    const COUNT: usize = TCP + STREAMS;
    #[derive(Default)]
    struct Poll {
        entries: [Entry; COUNT],
        slots: [usize; COUNT],
        len: usize,
    }
    impl Poll {
        fn push(&mut self, slot: usize, fd: Fd) {
            self.entries[self.len] = Entry {
                fd,
                events: INPUT,
                revents: 0,
            };
            self.slots[self.len] = slot;
            self.len += 1;
        }
        fn run(mut self) -> Result<Readiness> {
            let mut ready = Readiness::default();
            if self.len == 0 {
                return Ok(ready);
            }
            #[cfg(target_os = "horizon")]
            extern "C" {
                fn poll(entries: *mut Entry, count: u32, timeout: i32) -> i32;
            }
            #[cfg(windows)]
            #[link(name = "ws2_32")]
            extern "system" {
                #[link_name = "WSAPoll"]
                fn poll(entries: *mut Entry, count: u32, timeout: i32) -> i32;
            }
            // SAFETY: each entry borrows a live socket from the relay for
            // this zero-timeout call. poll writes at most len revents.
            let rc = unsafe { poll(self.entries.as_mut_ptr(), self.len as u32, 0) };
            if rc < 0 {
                return Err(io::Error::last_os_error());
            }
            if rc > 0 {
                for (i, entry) in self.entries[..self.len].iter().enumerate() {
                    ready.events[self.slots[i]] = entry.revents;
                }
            }
            Ok(ready)
        }
    }

    #[derive(Default)]
    pub(super) struct Readiness {
        events: [i16; COUNT],
    }
    impl Readiness {
        pub(super) fn snapshot(relay: &Relay) -> Result<Self> {
            let mut poll = Poll::default();
            for (i, l) in relay.listeners.iter().enumerate() {
                poll.push(i, fd(l));
            }
            for (i, lane) in relay.lanes.iter().enumerate() {
                if let Some(lane) = lane {
                    poll.push(LANES + i, fd(&lane.socket));
                }
            }
            for (i, stream) in relay.streams.iter().enumerate() {
                if let Socket::Ready(socket) = &stream.socket {
                    if !stream.eof {
                        poll.push(TCP + i, fd(socket));
                    }
                }
            }
            // An interrupted cycle can wait for the next exchange. During
            // restart the same error must abort the drain to avoid handing
            // old sockets or packets to the next companion.
            match poll.run() {
                Err(e) if transient(&e) => Ok(Self::default()),
                result => result,
            }
        }
        fn check(&self, slot: usize) -> Result<bool> {
            let events = self.events[slot];
            // Drain bytes even when FIN is reported in the same poll.
            if events == 0 || events & INPUT != 0 {
                Ok(events != 0)
            } else {
                Err(io::Error::other("USB socket poll error"))
            }
        }
        pub(super) fn listener(&self, i: usize) -> Result<bool> {
            self.check(i)
        }
        pub(super) fn lane(&self, i: usize) -> Result<bool> {
            self.check(LANES + i)
        }
        pub(super) fn stream(&self, i: usize) -> Result<bool> {
            // A peer closing its write half may surface only HUP. Its next
            // read returns EOF and must produce FIN rather than RESET.
            if self.events[TCP + i] == HANGUP {
                return Ok(true);
            }
            self.check(TCP + i)
        }
        pub(super) fn more(socket: &UdpSocket) -> Result<bool> {
            let mut poll = Poll::default();
            poll.push(0, fd(socket));
            poll.run()?.check(0)
        }
        pub(super) fn accurate(&self) -> bool {
            true
        }
        pub(super) fn pending(listener: &TcpListener) -> Result<bool> {
            let mut poll = Poll::default();
            poll.push(0, fd(listener));
            poll.run()?.check(0)
        }
    }
}
#[cfg(any(target_os = "horizon", windows))]
use readiness::Readiness;

// Non-Horizon/non-Windows sockets return WouldBlock directly.
#[cfg(not(any(target_os = "horizon", windows)))]
struct Readiness;
#[cfg(not(any(target_os = "horizon", windows)))]
impl Readiness {
    fn snapshot(_: &Relay) -> Result<Self> {
        Ok(Self)
    }
    fn accurate(&self) -> bool {
        false
    }
    fn listener(&self, _: usize) -> Result<bool> {
        Ok(true)
    }
    fn lane(&self, _: usize) -> Result<bool> {
        Ok(true)
    }
    fn stream(&self, _: usize) -> Result<bool> {
        Ok(true)
    }
    fn more(_: &UdpSocket) -> Result<bool> {
        Ok(true)
    }
    fn pending(_: &TcpListener) -> Result<bool> {
        Ok(true)
    }
}

fn bad() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Link {
    pub nonce: u64,
    /// Stable routing hint. Trust comes exclusively from the paired certificate.
    pub peer: u64,
    pub base: u16,
}
impl Link {
    fn validate(self) -> Result<()> {
        if self.nonce == 0 || self.peer == 0 || !(1029..=65514).contains(&self.base) {
            return Err(bad());
        }
        Ok(())
    }
    pub fn name(self) -> String {
        format!("usb-{:016x}.invalid", self.peer)
    }
}

struct Writer<'a> {
    b: &'a mut [u8],
    n: usize,
}
impl<'a> Writer<'a> {
    fn new(b: &'a mut [u8], link: Link, seq: u32) -> Result<Self> {
        if b.len() != MAX {
            return Err(bad());
        }
        b[..8].copy_from_slice(MAGIC);
        b[8..16].copy_from_slice(&link.nonce.to_le_bytes());
        b[16..24].copy_from_slice(&link.peer.to_le_bytes());
        b[24..28].copy_from_slice(&seq.to_le_bytes());
        b[28..30].copy_from_slice(&link.base.to_le_bytes());
        Ok(Self { b, n: HEAD })
    }
    fn room(&self) -> usize {
        MAX - self.n
    }
    fn put(&mut self, kind: u8, id: u16, data: &[u8]) -> bool {
        if self.room() < data.len() + 5 {
            return false;
        }
        let out = &mut self.b[self.n..];
        out[0] = kind;
        out[1..3].copy_from_slice(&id.to_le_bytes());
        out[3..5].copy_from_slice(&(data.len() as u16).to_le_bytes());
        out[5..5 + data.len()].copy_from_slice(data);
        self.n += 5 + data.len();
        true
    }
    fn finish(self) -> usize {
        self.b[30..32].copy_from_slice(&(self.n as u16).to_le_bytes());
        // Short packets terminate a larger posted read at every bus speed.
        if self.n < MAX && self.n & 63 == 0 {
            self.b[self.n] = 0;
            self.n + 1
        } else {
            self.n
        }
    }
}
fn decode(b: &[u8]) -> Result<(Link, u32, &[u8])> {
    if !(HEAD..=MAX).contains(&b.len()) || &b[..8] != MAGIC {
        return Err(bad());
    }
    let n = u16::from_le_bytes([b[30], b[31]]) as usize;
    if !(HEAD..=MAX).contains(&n) || b.len() != n + usize::from(n < MAX && n & 63 == 0) {
        return Err(bad());
    }
    let link = Link {
        nonce: u64::from_le_bytes(b[8..16].try_into().unwrap()),
        peer: u64::from_le_bytes(b[16..24].try_into().unwrap()),
        base: u16::from_le_bytes([b[28], b[29]]),
    };
    link.validate()?;
    let seq = u32::from_le_bytes(b[24..28].try_into().unwrap());
    let payload = &b[HEAD..n];
    let mut rest = payload;
    while !rest.is_empty() {
        if rest.len() < 5 {
            return Err(bad());
        }
        let id = u16::from_le_bytes([rest[1], rest[2]]);
        let size = u16::from_le_bytes([rest[3], rest[4]]) as usize;
        let valid = match rest[0] {
            OPEN => id != 0 && size == 1 && rest.get(5).is_some_and(|p| *p < 3),
            DATA => id != 0 && size > 0,
            FIN | RESET => id != 0 && size == 0,
            UDP => id < 6 && (1..=DATAGRAM).contains(&size),
            _ => false,
        };
        if !valid {
            return Err(bad());
        }
        rest = rest.get(5 + size..).ok_or_else(bad)?;
    }
    Ok((link, seq, payload))
}

// Even a loopback connect to a closed Windows port can take 100 ms. Only
// the PC has a dialer. Its single bounded worker exits with the sender.
type Connect = (u16, mpsc::Sender<Result<TcpStream>>);
fn connector() -> Result<mpsc::SyncSender<Connect>> {
    let (tx, jobs) = mpsc::sync_channel::<Connect>(STREAMS);
    std::thread::Builder::new()
        .name("Aria Link TCP".into())
        .spawn(move || {
            while let Ok((port, reply)) = jobs.recv() {
                let socket =
                    TcpStream::connect_timeout(&(LOCAL, port).into(), Duration::from_millis(100));
                let _ = reply.send(socket);
            }
        })?;
    Ok(tx)
}
enum Socket {
    Opening(mpsc::Receiver<Result<TcpStream>>),
    Ready(TcpStream),
}
impl Socket {
    fn ready(socket: TcpStream) -> Result<Self> {
        socket.set_nonblocking(true)?;
        socket.set_nodelay(true)?;
        Ok(Self::Ready(socket))
    }
}
#[derive(PartialEq)]
enum WriteState {
    Open,
    Draining,
    Closed,
}
// No blocking read or write may stall game traffic. TCP may queue briefly,
// but a slow consumer is reset rather than buffering an entire response.
struct Stream {
    id: u16,
    socket: Socket,
    pending: Vec<u8>,
    eof: bool,
    write: WriteState,
}
impl Stream {
    fn new(socket: Socket, id: u16) -> Self {
        Self {
            id,
            socket,
            pending: vec![],
            eof: false,
            write: WriteState::Open,
        }
    }
    fn pump(
        &mut self,
        w: &mut Writer<'_>,
        scratch: &mut [u8],
        readable: Result<bool>,
        stats: &mut TcpStats,
    ) -> Result<()> {
        if let Socket::Opening(result) = &self.socket {
            match result.try_recv() {
                Ok(s) => self.socket = Socket::ready(s?)?,
                Err(mpsc::TryRecvError::Empty) => return Ok(()),
                Err(_) => return Err(bad()),
            }
        }
        let Socket::Ready(socket) = &mut self.socket else {
            return Err(bad());
        };
        if !self.pending.is_empty() {
            match socket.write(&self.pending) {
                Ok(0) => {
                    let e = io::ErrorKind::WriteZero.into();
                    stats.record("write", &e);
                    return Err(e);
                }
                Ok(n) => {
                    stats.written_bytes = stats.written_bytes.wrapping_add(n as u32);
                    self.pending.drain(..n);
                }
                Err(e) if transient(&e) => {}
                Err(e) => {
                    stats.record("write", &e);
                    return Err(e);
                }
            }
        }
        if self.write == WriteState::Draining && self.pending.is_empty() {
            socket.shutdown(std::net::Shutdown::Write).ok();
            self.write = WriteState::Closed;
        }
        let readable = readable.map_err(|e| {
            let e = socket.take_error().ok().flatten().unwrap_or(e);
            stats.record("poll", &e);
            e
        })?;
        if !self.eof && w.room() > 5 && readable {
            match socket.read(&mut scratch[..w.room() - 5]) {
                Ok(0) => {
                    self.eof = true;
                    w.put(FIN, self.id, &[]);
                }
                Ok(n) => {
                    stats.read_bytes = stats.read_bytes.wrapping_add(n as u32);
                    w.put(DATA, self.id, &scratch[..n]);
                }
                Err(e) if transient(&e) => {}
                Err(e) => {
                    stats.record("read", &e);
                    return Err(e);
                }
            }
        }
        Ok(())
    }
}

struct Lane {
    socket: UdpSocket,
    peer: Option<SocketAddr>,
    pending: Vec<u8>,
    rtp: RtpSeqTracker,
}
struct Relay {
    connector: Option<mpsc::SyncSender<Connect>>,
    listeners: Vec<TcpListener>,
    lanes: Vec<Option<Lane>>,
    streams: Vec<Stream>,
    tcp_ports: [u16; 3],
    udp_ports: [u16; 6],
    next: u16,
    resets: Vec<u16>,
    scratch: Box<[u8]>,
    last_udp: Option<Instant>,
    activity: Instant,
    stats: TcpStats,
    udp_stats: UdpStats,
}
impl Relay {
    fn new(base: u16, device: bool) -> Result<Self> {
        let mut r = Self {
            connector: if device { None } else { Some(connector()?) },
            listeners: vec![],
            lanes: vec![],
            streams: vec![],
            tcp_ports: [base, base - 5, base + 21],
            udp_ports: [
                base + 9,
                base + 10,
                base + 11,
                base + 12,
                base + 13,
                base + 21,
            ],
            next: 0,
            resets: vec![],
            scratch: vec![0; MAX].into_boxed_slice(),
            last_udp: None,
            activity: Instant::now(),
            stats: TcpStats::default(),
            udp_stats: UdpStats::default(),
        };
        if device {
            for port in r.tcp_ports {
                let l = TcpListener::bind((LOCAL, port))?;
                l.set_nonblocking(true)?;
                r.listeners.push(l);
            }
        }
        for (i, port) in r.udp_ports.into_iter().enumerate() {
            r.lanes.push(if device {
                let socket = UdpSocket::bind((LOCAL, port))?;
                socket.set_nonblocking(true)?;
                let (rcv, snd) = tune_udp_socket(&socket, i == 0, true);
                if i == 0 {
                    r.udp_stats.video_rcvbuf = rcv;
                    r.udp_stats.video_sndbuf = snd;
                }
                Some(Lane {
                    socket,
                    peer: None,
                    pending: Vec::new(),
                    rtp: RtpSeqTracker::default(),
                })
            } else {
                None
            });
        }
        Ok(r)
    }
    fn restart(&mut self) -> Result<()> {
        // Rebinding a TCP port can fail during TIME_WAIT. Retain only the
        // listeners. Never forward leftover accepts, datagrams or replies.
        self.streams.clear();
        self.resets.clear();
        self.stats = TcpStats::default();
        self.udp_stats = UdpStats::default();
        for listener in &self.listeners {
            let mut drained = 0;
            while Readiness::pending(listener)? {
                match listener.accept() {
                    Ok(_) if drained < STREAMS => drained += 1,
                    Ok(_) => return Err(bad()),
                    Err(e) if e.kind() == WouldBlock => break,
                    Err(e) => return Err(e),
                }
            }
        }
        self.last_udp = None;
        for lane in self.lanes.iter_mut().flatten() {
            lane.peer = None;
            lane.pending.clear();
            lane.rtp.reset();
            // Keep ownership throughout restart, including during ephemeral
            // port allocation by another socket. Discard queued traffic.
            let mut drained = 0;
            while Readiness::more(&lane.socket)? {
                match lane.socket.recv_from(&mut self.scratch) {
                    Ok(_) if drained < 256 => drained += 1,
                    Ok(_) => return Err(bad()),
                    Err(e) if e.kind() == WouldBlock => break,
                    Err(e) => return Err(e),
                }
            }
        }
        if let Some(video) = self.lanes.first().and_then(|l| l.as_ref()) {
            let (rcv, snd) = read_sock_bufs(&video.socket);
            self.udp_stats.video_rcvbuf = rcv;
            self.udp_stats.video_sndbuf = snd;
        }
        Ok(())
    }
    fn expire(&mut self, now: Instant) {
        // Media sessions have no TCP-style close message. Stop polling the
        // old PC sockets and forget the client ports when the pings cease.
        if self
            .last_udp
            .is_some_and(|t| now.saturating_duration_since(t) >= QUIET)
        {
            for slot in &mut self.lanes {
                if self.listeners.is_empty() {
                    *slot = None;
                } else if let Some(lane) = slot {
                    lane.peer = None;
                    lane.pending.clear();
                    lane.rtp.reset();
                }
            }
            self.last_udp = None;
        }
    }
    fn datagram(&mut self, i: usize, bytes: &[u8]) -> Result<()> {
        // On the PC open a connected local UDP socket only after the
        // Switch sends its first GameStream ping. Never forward elsewhere.
        if self.lanes[i].is_none() {
            let socket = UdpSocket::bind((LOCAL, 0))?;
            socket.connect((LOCAL, self.udp_ports[i]))?;
            socket.set_nonblocking(true)?;
            let (rcv, snd) = tune_udp_socket(&socket, i == 0, false);
            if i == 0 {
                self.udp_stats.video_rcvbuf = rcv;
                self.udp_stats.video_sndbuf = snd;
            }
            self.lanes[i] = Some(Lane {
                socket,
                peer: None,
                pending: Vec::new(),
                rtp: RtpSeqTracker::default(),
            });
        }
        let lane = self.lanes[i].as_mut().unwrap();
        if self.listeners.is_empty() {
            self.udp_stats.record_send(lane.socket.send(bytes));
        } else {
            if i == 0 {
                self.udp_stats.observe_video_rtp(&mut lane.rtp, bytes);
            }
            if let Some(addr) = lane.peer {
                self.udp_stats.record_send(lane.socket.send_to(bytes, addr));
            } else {
                self.udp_stats.dropped_no_peer = self.udp_stats.dropped_no_peer.wrapping_add(1);
            }
        }
        Ok(())
    }
    fn datagram_batch(&mut self, i: usize, batch: &[&[u8]]) -> Result<()> {
        if batch.len() == 1 || self.listeners.is_empty() {
            for &bytes in batch {
                self.datagram(i, bytes)?;
            }
            return Ok(());
        }
        let lane = self.lanes[i].as_mut().ok_or_else(bad)?;
        if i == 0 {
            for &bytes in batch {
                self.udp_stats.observe_video_rtp(&mut lane.rtp, bytes);
            }
        }
        if let Some(addr) = lane.peer {
            send_udp_batch_with(
                &lane.socket,
                addr,
                batch,
                &mut self.udp_stats,
                platform_sendmmsg,
            );
        } else {
            self.udp_stats.dropped_no_peer = self
                .udp_stats
                .dropped_no_peer
                .wrapping_add(batch.len() as u32);
        }
        Ok(())
    }
    fn consume(&mut self, mut data: &[u8]) -> Result<()> {
        if !data.is_empty() {
            self.activity = Instant::now();
            self.expire(self.activity);
        }
        while !data.is_empty() {
            let kind = data[0];
            let id = u16::from_le_bytes([data[1], data[2]]);
            let len = u16::from_le_bytes([data[3], data[4]]) as usize;
            let body = &data[5..5 + len];
            data = &data[5 + len..];
            if kind == UDP {
                if !self.listeners.is_empty() {
                    // Coalesce consecutive UDP records for the same lane so Switch
                    // forwards up to 16 video datagrams in a single sendmmsg() IPC.
                    let mut batch = [body; SENDMMSG_MAX];
                    let mut count = 1usize;
                    while count < SENDMMSG_MAX && !data.is_empty() {
                        if data[0] != UDP || u16::from_le_bytes([data[1], data[2]]) != id {
                            break;
                        }
                        let next_len = u16::from_le_bytes([data[3], data[4]]) as usize;
                        batch[count] = &data[5..5 + next_len];
                        data = &data[5 + next_len..];
                        count += 1;
                    }
                    self.datagram_batch(id as usize, &batch[..count])?;
                } else {
                    self.datagram(id as usize, body)?;
                }
                self.last_udp = Some(self.activity);
                continue;
            }
            let index = self.streams.iter().position(|c| c.id == id);
            if kind == OPEN {
                if !self.listeners.is_empty()
                    || index.is_some()
                    || self.streams.len() >= STREAMS
                    || self.resets.len() >= STREAMS
                {
                    return Err(bad());
                }
                let port = self.tcp_ports[body[0] as usize];
                let (reply, rx) = mpsc::channel();
                let connector = self.connector.as_ref().ok_or_else(bad)?;
                if connector.try_send((port, reply)).is_ok() {
                    self.streams.push(Stream::new(Socket::Opening(rx), id));
                } else {
                    self.resets.push(id);
                }
            } else if let Some(i) = index {
                let c = &mut self.streams[i];
                if kind == RESET {
                    self.stats.resets = self.stats.resets.wrapping_add(1);
                    self.stats
                        .record("peer", &io::ErrorKind::ConnectionReset.into());
                    self.streams.swap_remove(i);
                } else if kind == FIN && c.write == WriteState::Open {
                    c.write = WriteState::Draining;
                } else if c.write != WriteState::Open || c.pending.len() + body.len() > QUEUE {
                    self.stats.resets = self.stats.resets.wrapping_add(1);
                    self.stats.record("queue", &bad());
                    self.streams.swap_remove(i);
                    self.resets.push(id);
                } else {
                    c.pending.extend_from_slice(body);
                }
            }
        }
        Ok(())
    }
    fn produce(&mut self, w: &mut Writer<'_>) -> Result<()> {
        let now = Instant::now();
        self.expire(now);
        if !self.streams.is_empty() {
            self.streams.rotate_left(1);
        }
        // Keep stream indices stable until each polled socket is serviced.
        let ready = Readiness::snapshot(self).inspect_err(|e| self.stats.record("poll", e))?;
        for id in self.resets.drain(..) {
            w.put(RESET, id, &[]);
        }
        for (i, l) in self.listeners.iter().enumerate() {
            if self.streams.len() >= STREAMS {
                break;
            }
            if !ready
                .listener(i)
                .inspect_err(|e| self.stats.record("listen", e))?
            {
                continue;
            }
            if let Some((socket, addr)) =
                accept_result(l.accept()).inspect_err(|e| self.stats.record("accept", e))?
            {
                if !addr.ip().is_loopback() {
                    continue;
                }
                loop {
                    self.next = self.next.wrapping_add(1).max(1);
                    if !self.streams.iter().any(|s| s.id == self.next) {
                        break;
                    }
                }
                let stream = Stream::new(
                    Socket::ready(socket).inspect_err(|e| self.stats.record("setup", e))?,
                    self.next,
                );
                self.stats.accepted = self.stats.accepted.wrapping_add(1);
                w.put(OPEN, self.next, &[i as u8]);
                self.streams.push(stream);
            }
        }
        // Service control and audio ahead of bulk video. Never fragment a datagram.
        // Pack right up to MAX using a 1-datagram-per-lane overflow stash so
        // 1024-byte video bursts fill up to 15 packets (old check packed 12).
        // When a ready TCP stream actually has data waiting, reserve headroom
        // so saturated video bursts cannot starve TLS/HTTPS/RTSP down to a
        // 317-byte tail. Never reserve for idle or still-connecting sockets.
        let tcp_readable = ready.accurate()
            && self.streams.iter().enumerate().any(|(idx, s)| {
                matches!(s.socket, Socket::Ready(_))
                    && !s.eof
                    && ready.stream(idx).unwrap_or(false)
            });
        let video_reserve = if tcp_readable { 4096 } else { 0 };
        let mut batch: u16 = 0;
        for i in [1, 2, 3, 4, 5, 0] {
            let Some(lane) = &mut self.lanes[i] else {
                continue;
            };
            let reserve = if i == 0 { video_reserve } else { 0 };
            if !lane.pending.is_empty() {
                if w.room() < reserve + 5 + lane.pending.len()
                    || !w.put(UDP, i as u16, &lane.pending)
                {
                    continue;
                }
                lane.pending.clear();
                batch = batch.saturating_add(1);
                self.udp_stats.packed_datagrams = self.udp_stats.packed_datagrams.wrapping_add(1);
                self.last_udp = Some(now);
            }
            // Avoid a wasted trailing poll()/recv_from()/copy on saturated video
            // batches (15 * 1069 B leaves 317 B, too small for a video packet).
            let min_room = reserve + if i == 0 { 1024 + 5 } else { 6 };
            let mut oversized_seen = 0u8;
            let mut readable = w.room() >= min_room && ready.lane(i)?;
            while w.room() >= min_room && readable {
                let (n, addr) = match lane.socket.recv_from(&mut self.scratch) {
                    Ok(pair) => pair,
                    Err(e) if transient(&e) => break,
                    Err(e) => {
                        self.udp_stats.recv_errors = self.udp_stats.recv_errors.wrapping_add(1);
                        self.udp_stats.last_errno = e.raw_os_error().unwrap_or(0);
                        break;
                    }
                };
                if n == 0 || !addr.ip().is_loopback() {
                    break;
                }
                if n > DATAGRAM {
                    self.udp_stats.dropped_oversized =
                        self.udp_stats.dropped_oversized.wrapping_add(1);
                    oversized_seen += 1;
                    if oversized_seen >= 16 {
                        break;
                    }
                    readable = w.room() >= min_room && Readiness::more(&lane.socket)?;
                    continue;
                }
                lane.peer = Some(addr);
                if i == 0 && self.listeners.is_empty() {
                    self.udp_stats
                        .observe_video_rtp(&mut lane.rtp, &self.scratch[..n]);
                }
                if w.room() < reserve + 5 + n || !w.put(UDP, i as u16, &self.scratch[..n]) {
                    lane.pending.clear();
                    lane.pending.extend_from_slice(&self.scratch[..n]);
                    self.udp_stats.stashed_datagrams =
                        self.udp_stats.stashed_datagrams.wrapping_add(1);
                    break;
                }
                batch = batch.saturating_add(1);
                self.udp_stats.packed_datagrams = self.udp_stats.packed_datagrams.wrapping_add(1);
                self.last_udp = Some(now);
                readable = w.room() >= min_room && Readiness::more(&lane.socket)?;
            }
        }
        if batch > self.udp_stats.max_batch {
            self.udp_stats.max_batch = batch;
        }
        let mut index = 0;
        self.streams.retain_mut(|s| {
            let readable = ready.stream(index);
            index += 1;
            if s.pump(w, &mut self.scratch, readable, &mut self.stats)
                .is_err()
            {
                self.stats.resets = self.stats.resets.wrapping_add(1);
                self.resets.push(s.id);
                return false;
            }
            !(s.eof && s.write == WriteState::Closed)
        });
        if w.n > HEAD {
            self.activity = now;
        }
        Ok(())
    }
}

/// PC drives every exchange, including idle heartbeats.
pub struct Host {
    link: Link,
    seq: u32,
    relay: Relay,
}
impl Host {
    pub fn new(link: Link) -> Result<Self> {
        link.validate()?;
        Ok(Self {
            link,
            seq: 0,
            relay: Relay::new(link.base, false)?,
        })
    }
    pub fn send(&mut self, out: &mut [u8]) -> Result<usize> {
        let mut w = Writer::new(out, self.link, self.seq)?;
        if self.seq != 0 {
            self.relay.produce(&mut w)?;
        }
        Ok(w.finish())
    }
    pub fn receive(&mut self, b: &[u8]) -> Result<()> {
        let (link, seq, data) = decode(b)?;
        if link != self.link || seq != self.seq {
            return Err(bad());
        }
        self.relay.consume(data)?;
        self.seq = self.seq.wrapping_add(1).max(1);
        Ok(())
    }
    pub fn streaming(&self) -> bool {
        self.relay.last_udp.is_some_and(|t| t.elapsed() < QUIET)
    }
    pub fn idle(&self) -> bool {
        (self.relay.streams.is_empty() || self.relay.activity.elapsed() >= QUIET)
            && !self.streaming()
    }
    pub fn udp_stats(&self) -> UdpStats {
        self.relay.udp_stats
    }
}

#[derive(Default)]
pub struct Device {
    session: Option<Host>,
}
impl Device {
    pub fn tcp_stats(&self) -> TcpStats {
        self.session
            .as_ref()
            .map(|h| h.relay.stats)
            .unwrap_or_default()
    }
    pub fn udp_stats(&self) -> UdpStats {
        self.session
            .as_ref()
            .map(|h| h.relay.udp_stats)
            .unwrap_or_default()
    }
    pub fn reset(&mut self) {
        self.session = None
    }
    pub fn link(&self) -> Option<Link> {
        self.session.as_ref().map(|h| h.link)
    }
    pub fn exchange(&mut self, b: &[u8], out: &mut [u8]) -> Result<usize> {
        let (link, seq, data) = decode(b)?;
        if seq == 0 {
            // Opening a new companion may replace a paused session. Repeating
            // the current handshake must never discard active sockets.
            if !data.is_empty() || self.link().is_some_and(|old| old.nonce == link.nonce) {
                return Err(bad());
            }
            let relay =
                if let Some(mut old) = self.session.take().filter(|h| h.link.base == link.base) {
                    old.relay.restart()?;
                    old.relay
                } else {
                    Relay::new(link.base, true)?
                };
            self.session = Some(Host { link, seq, relay });
        }
        let h = self.session.as_mut().ok_or_else(bad)?;
        if link != h.link || seq != h.seq {
            return Err(bad());
        }
        h.relay.consume(data)?;
        let mut w = Writer::new(out, link, seq)?;
        h.relay.produce(&mut w)?;
        h.seq = h.seq.wrapping_add(1).max(1);
        Ok(w.finish())
    }
}

#[cfg(test)]
mod tests;
