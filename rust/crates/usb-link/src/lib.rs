//! One ordered, bounded exchange per USB transaction. All port numbers
//! originate in the local PC configuration. No peer-selected destinations.
use io::{ErrorKind::WouldBlock, Result};
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::time::Duration;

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

// No blocking read or write may stall game traffic. TCP may queue briefly,
// but a slow consumer is reset rather than buffering an entire response.
struct Stream {
    id: u16,
    socket: TcpStream,
    pending: Vec<u8>,
    eof: bool,
    closing: bool,
}
impl Stream {
    fn new(socket: TcpStream, id: u16) -> Result<Self> {
        socket.set_nonblocking(true)?;
        socket.set_nodelay(true)?;
        Ok(Self {
            id,
            socket,
            pending: vec![],
            eof: false,
            closing: false,
        })
    }
    fn flush(&mut self) -> Result<()> {
        if !self.pending.is_empty() {
            match self.socket.write(&self.pending) {
                Ok(0) => return Err(bad()),
                Ok(n) => {
                    self.pending.drain(..n);
                }
                Err(e) if e.kind() == WouldBlock => return Ok(()),
                Err(e) => return Err(e),
            }
        }
        if self.closing && self.pending.is_empty() {
            self.socket.shutdown(std::net::Shutdown::Write).ok();
        }
        Ok(())
    }
}

struct Lane {
    socket: UdpSocket,
    peer: Option<SocketAddr>,
}
struct Relay {
    listeners: Vec<TcpListener>,
    lanes: Vec<Option<Lane>>,
    streams: Vec<Stream>,
    tcp_ports: [u16; 3],
    udp_ports: [u16; 6],
    next: u16,
    resets: Vec<u16>,
    scratch: Box<[u8]>,
}
impl Relay {
    fn new(base: u16, device: bool) -> Result<Self> {
        let mut r = Self {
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
        };
        if device {
            for port in r.tcp_ports {
                let l = TcpListener::bind((LOCAL, port))?;
                l.set_nonblocking(true)?;
                r.listeners.push(l);
            }
        }
        for port in r.udp_ports {
            r.lanes.push(if device {
                let socket = UdpSocket::bind((LOCAL, port))?;
                socket.set_nonblocking(true)?;
                Some(Lane { socket, peer: None })
            } else {
                None
            });
        }
        Ok(r)
    }
    fn datagram(&mut self, i: usize, bytes: &[u8]) -> Result<()> {
        // On the PC open a connected local UDP socket only after the
        // Switch sends its first GameStream ping. Never forward elsewhere.
        if self.lanes[i].is_none() {
            let socket = UdpSocket::bind((LOCAL, 0))?;
            socket.connect((LOCAL, self.udp_ports[i]))?;
            socket.set_nonblocking(true)?;
            self.lanes[i] = Some(Lane { socket, peer: None });
        }
        let lane = self.lanes[i].as_ref().unwrap();
        if self.listeners.is_empty() {
            let _ = lane.socket.send(bytes);
        } else if let Some(addr) = lane.peer {
            let _ = lane.socket.send_to(bytes, addr);
        }
        Ok(())
    }
    fn consume(&mut self, mut data: &[u8]) -> Result<()> {
        while !data.is_empty() {
            let kind = data[0];
            let id = u16::from_le_bytes([data[1], data[2]]);
            let len = u16::from_le_bytes([data[3], data[4]]) as usize;
            let body = &data[5..5 + len];
            data = &data[5 + len..];
            if kind == UDP {
                self.datagram(id as usize, body)?;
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
                match TcpStream::connect_timeout(&(LOCAL, port).into(), Duration::from_millis(100))
                    .and_then(|s| Stream::new(s, id))
                {
                    Ok(s) => self.streams.push(s),
                    Err(_) => self.resets.push(id),
                }
            } else if let Some(i) = index {
                let c = &mut self.streams[i];
                if kind == RESET {
                    self.streams.swap_remove(i);
                } else if kind == FIN {
                    c.closing = true;
                } else if c.closing || c.pending.len() + body.len() > QUEUE {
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
        for id in self.resets.drain(..) {
            w.put(RESET, id, &[]);
        }
        for (i, l) in self.listeners.iter().enumerate() {
            if self.streams.len() >= STREAMS {
                break;
            }
            if let Ok((socket, addr)) = l.accept() {
                if !addr.ip().is_loopback() {
                    continue;
                }
                loop {
                    self.next = self.next.wrapping_add(1).max(1);
                    if !self.streams.iter().any(|s| s.id == self.next) {
                        break;
                    }
                }
                let stream = Stream::new(socket, self.next)?;
                w.put(OPEN, self.next, &[i as u8]);
                self.streams.push(stream);
            }
        }
        // Service control and audio ahead of bulk video. Never fragment a datagram.
        for i in [1, 2, 3, 4, 5, 0] {
            let Some(lane) = &mut self.lanes[i] else {
                continue;
            };
            while w.room() >= DATAGRAM + 5 {
                let Ok((n, addr)) = lane.socket.recv_from(&mut self.scratch) else {
                    break;
                };
                if n == 0 || n > DATAGRAM || !addr.ip().is_loopback() {
                    break;
                }
                lane.peer = Some(addr);
                w.put(UDP, i as u16, &self.scratch[..n]);
            }
        }
        if !self.streams.is_empty() {
            self.streams.rotate_left(1);
        }
        self.streams.retain_mut(|s| {
            if s.flush().is_err() {
                self.resets.push(s.id);
                return false;
            }
            if !s.eof && w.room() > 5 {
                match s.socket.read(&mut self.scratch[..w.room() - 5]) {
                    Ok(0) => {
                        s.eof = true;
                        w.put(FIN, s.id, &[]);
                    }
                    Ok(n) => {
                        w.put(DATA, s.id, &self.scratch[..n]);
                    }
                    Err(e) if e.kind() == WouldBlock => {}
                    Err(_) => {
                        self.resets.push(s.id);
                        return false;
                    }
                }
            }
            !(s.eof && s.closing && s.pending.is_empty())
        });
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
        self.relay.lanes.iter().any(Option::is_some)
    }
    pub fn idle(&self) -> bool {
        self.relay.streams.is_empty() && !self.streaming()
    }
}

#[derive(Default)]
pub struct Device {
    session: Option<Host>,
}
impl Device {
    pub fn reset(&mut self) {
        self.session = None
    }
    pub fn link(&self) -> Option<Link> {
        self.session.as_ref().map(|h| h.link)
    }
    pub fn exchange(&mut self, b: &[u8], out: &mut [u8]) -> Result<usize> {
        let (link, seq, data) = decode(b)?;
        if seq == 0 {
            if !data.is_empty() {
                return Err(bad());
            }
            self.reset();
            self.session = Some(Host {
                link,
                seq,
                relay: Relay::new(link.base, true)?,
            });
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
