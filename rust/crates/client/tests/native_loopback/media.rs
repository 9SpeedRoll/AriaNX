use artemis_stream::{
    AudioRenderer, DecodeResult, DecodeUnit, OpusConfig, VideoFormat, VideoRenderer,
};
use std::io::ErrorKind;
use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::{Arc, Mutex};

// Annex B, a single 1280x720 black frame. SPS, PPS and IDR only.
const CLIP: &[u8] = include_bytes!("black.h264");
pub const SILENCE: &[u8] = &[0xec, 0xff, 0xfe]; // Opus CELT, stereo, 5 ms

pub struct Socket(UdpSocket);
impl Socket {
    pub fn bind() -> Self {
        let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        socket.set_nonblocking(true).unwrap();
        Self(socket)
    }
    pub fn port(&self) -> u16 {
        self.0.local_addr().unwrap().port()
    }
    pub fn ping(&self) -> Option<SocketAddr> {
        let mut buf = [0u8; 64];
        match self.0.recv_from(&mut buf) {
            Ok((n, peer)) => {
                assert_eq!(peer.ip(), Ipv4Addr::LOCALHOST);
                assert_eq!(&buf[..n], b"PING");
                Some(peer)
            }
            Err(e) if e.kind() == ErrorKind::WouldBlock => None,
            Err(e) => panic!("ping failed: {e}"),
        }
    }
    fn send(&self, peer: SocketAddr, bytes: &[u8]) {
        assert_eq!(peer.ip(), Ipv4Addr::LOCALHOST);
        assert_eq!(self.0.send_to(bytes, peer).unwrap(), bytes.len());
    }
    pub fn video(&self, peer: SocketAddr, frame: u16) {
        let mut bytes = rtp(0x90, 96, frame, u32::from(frame) * 1500);
        bytes.extend([0; 4]); // RTP extension
        bytes.extend((u32::from(frame) << 8).to_le_bytes());
        bytes.extend(u32::from(frame).to_le_bytes());
        bytes.extend([7, 0, 0x10, 0]); // picture, start + end of frame, one FEC block
        bytes.extend((1_u32 << 22).to_le_bytes()); // one data shard, no parity
        bytes.extend([1, 0, 0, 2, 0, 0, 0, 0]); // Gen7 IDR
        bytes.extend(&CLIP[..39]);
        bytes.push(0); // normalize the IDR prefix to a four-byte start code
        bytes.extend(&CLIP[39..]);
        self.send(peer, &bytes);
    }
    pub fn audio(&self, peer: SocketAddr, seq: u16, payload: &[u8]) {
        let mut bytes = rtp(0x80, 97, seq, u32::from(seq) * 240);
        bytes.extend(payload);
        self.send(peer, &bytes);
    }
}
fn rtp(flags: u8, payload: u8, seq: u16, timestamp: u32) -> Vec<u8> {
    let mut data = vec![flags, payload];
    data.extend(seq.to_be_bytes());
    data.extend(timestamp.to_be_bytes());
    data.extend(1_u32.to_be_bytes());
    data
}

#[derive(Debug, Default)]
pub struct Observed {
    #[cfg(any(feature = "switch-remote", feature = "switch-tailscale"))]
    pub tunneled: Vec<bool>,
    pub video: Vec<&'static str>,
    pub audio: Vec<&'static str>,
    pub format: Option<VideoFormat>,
    pub opus: Option<OpusConfig>,
    pub idr: bool,
    pub silence: bool,
}

#[derive(Clone, Default)]
pub struct Probe(pub Arc<Mutex<Observed>>);

impl VideoRenderer for Probe {
    fn setup(&self, format: VideoFormat) -> i32 {
        let mut seen = self.0.lock().unwrap();
        #[cfg(any(feature = "switch-remote", feature = "switch-tailscale"))]
        seen.tunneled.push(crate::ports::check_binding());
        seen.video.push("setup");
        seen.format = Some(format);
        0
    }
    fn start(&self) {
        self.0.lock().unwrap().video.push("start");
    }
    fn submit(&self, frame: DecodeUnit<'_>) -> DecodeResult {
        if frame.idr
            && frame.number > 0
            && frame
                .fragments
                .iter()
                .any(|f| f.kind == 1 && f.bytes == &CLIP[..29])
            && frame
                .fragments
                .iter()
                .any(|f| f.kind == 2 && f.bytes == &CLIP[29..39])
            && frame
                .fragments
                .iter()
                .any(|f| f.kind == 0 && f.bytes.ends_with(&CLIP[39..]))
        {
            self.0.lock().unwrap().idr = true;
        }
        DecodeResult::Ok
    }
    fn stop(&self) {
        self.0.lock().unwrap().video.push("stop");
    }
    fn cleanup(&self) {
        let mut seen = self.0.lock().unwrap();
        #[cfg(any(feature = "switch-remote", feature = "switch-tailscale"))]
        seen.tunneled.push(crate::ports::check_binding());
        seen.video.push("cleanup");
    }
}
impl AudioRenderer for Probe {
    fn init(&self, _: u32, opus: OpusConfig) -> i32 {
        let mut seen = self.0.lock().unwrap();
        seen.audio.push("init");
        seen.opus = Some(opus);
        0
    }
    fn start(&self) {
        self.0.lock().unwrap().audio.push("start");
    }
    fn play(&self, packet: Option<&[u8]>) {
        if packet == Some(SILENCE) {
            self.0.lock().unwrap().silence = true;
        }
    }
    fn stop(&self) {
        self.0.lock().unwrap().audio.push("stop");
    }
    fn cleanup(&self) {
        self.0.lock().unwrap().audio.push("cleanup");
    }
}
