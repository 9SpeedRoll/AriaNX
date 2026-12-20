//! In-memory wire formats. A decoded packet never changes route state by itself.
use crate::{
    control::MAX_MAP,
    path::{valid, MAX_CANDIDATES},
    Key, Result,
};
use crypto_box::{aead::Aead, PublicKey, SalsaBox, SecretKey};
use std::net::{Ipv4Addr, SocketAddrV4};

pub use crate::path::TxId;
const MAX_PACKET: usize = 65536;
const MAX_INFO: usize = 1 << 20;

#[derive(Clone, Copy)]
pub enum Format {
    Map,
    /// The original TailscaleProtocol decoder caps the entire payload at 64 KiB.
    Derp,
    /// TailscaleDerp session framing allows the key plus a full 64 KiB packet.
    DerpInfo,
}
impl Format {
    fn sizes(self) -> (usize, usize) {
        match self {
            Self::Map => (4, MAX_MAP),
            Self::Derp => (5, MAX_PACKET),
            Self::DerpInfo => (5, MAX_INFO),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Frame {
    Map(Vec<u8>),
    Derp(u8, Vec<u8>),
}

pub struct Decoder {
    format: Format,
    buf: Vec<u8>,
}
impl Decoder {
    pub fn new(format: Format) -> Self {
        Self {
            format,
            buf: Vec::new(),
        }
    }
    pub fn append(&mut self, bytes: &[u8]) -> Result<()> {
        let (header, max) = self.format.sizes();
        if bytes.len() > header + max - self.buf.len() {
            self.buf.clear();
            return Err("receive buffer limit exceeded");
        }
        self.buf.extend_from_slice(bytes);
        Ok(())
    }
    pub fn take(&mut self) -> Result<Option<Frame>> {
        let (header, max) = self.format.sizes();
        if self.buf.len() < header {
            return Ok(None);
        }
        let bytes = self.buf[header - 4..header].try_into().unwrap();
        let size = match self.format {
            Format::Map => u32::from_le_bytes(bytes),
            _ => u32::from_be_bytes(bytes),
        } as usize;
        if size > max {
            self.buf.clear();
            return Err("oversized frame");
        }
        if self.buf.len() < header + size {
            return Ok(None);
        }
        let data = self.buf[header..header + size].to_vec();
        let frame = match self.format {
            Format::Map => Frame::Map(data),
            _ => Frame::Derp(self.buf[0], data),
        };
        self.buf.drain(..header + size);
        Ok(Some(frame))
    }
}

pub fn derp_frame(kind: u8, data: &[u8]) -> Result<Vec<u8>> {
    if data.len() > MAX_INFO {
        return Err("oversized DERP frame");
    }
    let mut frame = vec![kind];
    frame.extend_from_slice(&(data.len() as u32).to_be_bytes());
    frame.extend_from_slice(data);
    Ok(frame)
}
pub fn send_packet(dest: &Key, packet: &[u8]) -> Result<Vec<u8>> {
    if packet.is_empty() {
        return Err("empty DERP packet");
    }
    if packet.len() > MAX_PACKET {
        return Err("oversized DERP packet");
    }
    derp_frame(4, &[dest.as_slice(), packet].concat())
}
pub fn recv_packet(frame: &Frame) -> Option<(Key, &[u8])> {
    let Frame::Derp(5, data) = frame else {
        return None;
    };
    if data.len() > 32 + MAX_PACKET {
        return None;
    }
    Some((data.get(..32)?.try_into().ok()?, &data[32..]))
}

fn seal(private: &SecretKey, peer: Key, msg: &[u8]) -> Result<Vec<u8>> {
    if peer == [0; 32] {
        return Err("missing peer key");
    }
    let mut nonce = [0; 24];
    getrandom::getrandom(&mut nonce).map_err(|_| "nonce unavailable")?;
    let cipher = SalsaBox::new(&PublicKey::from(peer), private);
    let boxed = cipher
        .encrypt((&nonce).into(), msg)
        .map_err(|_| "box encryption failed")?;
    Ok([private.public_key().as_bytes().as_slice(), &nonce, &boxed].concat())
}
fn open(private: &SecretKey, peer: Key, body: &[u8]) -> Option<Vec<u8>> {
    if peer == [0; 32] || body.len() < 40 {
        return None;
    }
    SalsaBox::new(&PublicKey::from(peer), private)
        .decrypt(body[..24].into(), &body[24..])
        .ok()
}

pub fn server_key(frame: &Frame) -> Option<Key> {
    let Frame::Derp(1, data) = frame else {
        return None;
    };
    data.strip_prefix(b"DERP\xf0\x9f\x94\x91")?
        .get(..32)?
        .try_into()
        .ok()
}
pub fn client_info(private: &SecretKey, server: Key) -> Result<Vec<u8>> {
    derp_frame(2, &seal(private, server, br#"{"version":2}"#)?)
}
pub fn server_info(private: &SecretKey, server: Key, frame: &Frame) -> Option<Vec<u8>> {
    let Frame::Derp(3, data) = frame else {
        return None;
    };
    open(private, server, data)
}

const COOKIE: u32 = 0x2112a442;
pub fn stun_request(tx: TxId, fingerprint: bool) -> Vec<u8> {
    let mut out = vec![0, 1, 0, if fingerprint { 20 } else { 0 }];
    out.extend_from_slice(&COOKIE.to_be_bytes());
    out.extend_from_slice(&tx);
    if fingerprint {
        out.extend_from_slice(b"\x80\x22\0\x08tailnode");
        let fp = crc32fast::hash(&out) ^ 0x5354554e;
        out.extend_from_slice(b"\x80\x28\0\x04");
        out.extend_from_slice(&fp.to_be_bytes());
    }
    out
}
fn be16(data: &[u8]) -> u16 {
    u16::from_be_bytes([data[0], data[1]])
}
pub fn stun_response(packet: &[u8], tx: TxId) -> Option<SocketAddrV4> {
    if packet.len() < 20
        || be16(packet) != 0x101
        || packet[4..8] != COOKIE.to_be_bytes()
        || packet[8..20] != tx
    {
        return None;
    }
    let len = be16(&packet[2..]) as usize;
    if !len.is_multiple_of(4) {
        return None;
    }
    let mut attrs = packet.get(20..20 + len)?;
    let mut legacy = None;
    while attrs.len() >= 4 {
        let kind = be16(attrs);
        let len = be16(&attrs[2..]) as usize;
        let value = attrs.get(4..4 + len)?;
        if matches!(kind, 1 | 32) && len == 8 && value[1] == 1 {
            let mask = if kind == 32 { COOKIE } else { 0 };
            let ip = u32::from_be_bytes(value[4..8].try_into().ok()?) ^ mask;
            let port = be16(&value[2..]) ^ ((mask >> 16) as u16);
            let addr = SocketAddrV4::new(ip.into(), port);
            if valid(addr) {
                if kind == 32 {
                    return Some(addr);
                }
                legacy.get_or_insert(addr);
            }
        }
        attrs = attrs.get(4 + ((len + 3) & !3)..)?;
    }
    legacy
}

const MAGIC: &[u8] = b"TS\xf0\x9f\x92\xac";
#[derive(Debug, PartialEq, Eq)]
pub enum Disco {
    Ping(TxId, Option<Key>),
    Pong(TxId, Option<SocketAddrV4>),
    CallMeMaybe(Vec<SocketAddrV4>),
}

fn put_addr(buf: &mut Vec<u8>, ep: SocketAddrV4) {
    buf.extend_from_slice(&ep.ip().to_ipv6_mapped().octets());
    buf.extend_from_slice(&ep.port().to_be_bytes());
}
fn get_addr(data: &[u8]) -> Option<SocketAddrV4> {
    if data[..12] != [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 255, 255] {
        return None;
    }
    let ip = Ipv4Addr::from(<[u8; 4]>::try_from(&data[12..16]).ok()?);
    let ep = SocketAddrV4::new(ip, be16(&data[16..]));
    valid(ep).then_some(ep)
}
impl Disco {
    pub fn encode(&self) -> Vec<u8> {
        let mut buf = Vec::new();
        match self {
            Self::Ping(tx, key) => {
                buf.extend_from_slice(&[1, 0]);
                buf.extend_from_slice(tx);
                if let Some(k) = key {
                    buf.extend_from_slice(k);
                }
            }
            Self::Pong(tx, source) => {
                buf.extend_from_slice(&[2, 0]);
                buf.extend_from_slice(tx);
                if let Some(ep) = source {
                    put_addr(&mut buf, *ep)
                } else {
                    buf.extend_from_slice(&[0; 18]);
                }
            }
            Self::CallMeMaybe(endpoints) => {
                buf.extend_from_slice(&[3, 0]);
                for ep in endpoints.iter().take(MAX_CANDIDATES) {
                    put_addr(&mut buf, *ep);
                }
            }
        }
        buf
    }
    pub fn decode(buf: &[u8]) -> Option<Self> {
        let tx = || buf.get(2..14)?.try_into().ok();
        match buf {
            [1, 0, ..] => Some(Self::Ping(
                tx()?,
                buf.get(14..46).and_then(|k| k.try_into().ok()),
            )),
            [2, 0, ..] => Some(Self::Pong(tx()?, get_addr(buf.get(14..32)?))),
            [3, 0, rest @ ..] if rest.len().is_multiple_of(18) => Some(Self::CallMeMaybe(
                rest.as_chunks::<18>()
                    .0
                    .iter()
                    .filter_map(|bytes| get_addr(bytes))
                    .take(MAX_CANDIDATES)
                    .collect(),
            )),
            _ => None,
        }
    }
    pub fn seal(&self, private: &SecretKey, peer: Key) -> Result<Vec<u8>> {
        Ok([MAGIC, &seal(private, peer, &self.encode())?].concat())
    }
    pub fn sender(packet: &[u8]) -> Option<Key> {
        packet.strip_prefix(MAGIC)?.get(..56)?[..32].try_into().ok()
    }
    pub fn open(packet: &[u8], private: &SecretKey, expected: Key) -> Option<Self> {
        if packet.len() > MAX_PACKET || Self::sender(packet)? != expected {
            return None;
        }
        Self::decode(&open(private, expected, &packet[38..])?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn libsodium_client_info_vector() {
        let alice = SecretKey::from(std::array::from_fn::<_, 32, _>(|i| i as u8));
        let bob = SecretKey::from(std::array::from_fn::<_, 32, _>(|i| 128 + i as u8));
        let nonce: [u8; 24] = std::array::from_fn(|i| 17 + i as u8);
        let v = SalsaBox::new(&bob.public_key(), &alice)
            .encrypt((&nonce).into(), br#"{"version":2}"#.as_slice())
            .unwrap();
        assert_eq!(v,b"\x65\x41\x7c\x8c\xa2\xae\xaf\xa5\x31\xde\xf2\xb1\xee\xe9\xcb\x3e\x7c\x3f\x4d\x53\x3f\xa0\x1b\xac\x33\x8f\xd4\x72\x1a");
    }
}
