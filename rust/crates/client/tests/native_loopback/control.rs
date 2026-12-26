//! A one-peer control server. Use the same ENet fork as the client.
//! These are C ABI prefixes from moonlight-common-c/enet/include/enet/enet.h
//! for Win64 and Linux x86_64. C owns all hosts, peers and packets.
use crate::Protocol;
use std::ffi::c_void;
use std::ptr::NonNull;

#[repr(C, align(8))]
struct Address {
    len: u32,
    padding: u32,
    // sockaddr_storage with a sockaddr_in in its first 16 bytes
    family: u16,
    port: u16,
    ip: [u8; 4],
    reserved: [u8; 120],
}
#[repr(C)]
struct Host {
    #[cfg(windows)]
    socket: usize,
    #[cfg(target_os = "linux")]
    socket: i32,
    wildcard: i32,
    address: Address,
}
#[repr(C)]
struct Packet {
    references: usize,
    flags: u32,
    data: *const u8,
    len: usize,
}
#[derive(Default)]
#[repr(C)]
struct Event {
    kind: i32,
    peer: *mut c_void,
    channel: u8,
    data: u32,
    packet: *mut Packet,
}

unsafe extern "C" {
    fn enet_initialize() -> i32;
    fn enet_deinitialize();
    fn enet_host_create(
        family: i32,
        address: *const Address,
        peers: usize,
        channels: usize,
        incoming: u32,
        outgoing: u32,
    ) -> *mut Host;
    fn enet_host_destroy(host: *mut Host);
    fn enet_host_service(host: *mut Host, event: *mut Event, timeout_ms: u32) -> i32;
    fn enet_host_flush(host: *mut Host);
    fn enet_packet_create(data: *const u8, len: usize, flags: u32) -> *mut Packet;
    fn enet_packet_destroy(packet: *mut Packet);
    fn enet_peer_disconnect(peer: *mut c_void, data: u32);
    fn enet_peer_send(peer: *mut c_void, channel: u8, packet: *mut Packet) -> i32;
}

pub struct Control {
    protocol: Protocol,
    host: NonNull<Host>,
    peer: Option<NonNull<c_void>>,
    pub started: [bool; 2],
    pub keys: usize,
    pub mouse: Vec<Vec<u8>>,
    pub gamepad: Vec<std::time::Instant>,
}

impl Control {
    pub fn bind(protocol: Protocol) -> Self {
        const AF_INET: i32 = 2;
        let local = Address {
            len: 16,
            padding: 0,
            family: AF_INET as u16,
            port: 0,
            ip: [127, 0, 0, 1],
            reserved: [0; 120],
        };
        // SAFETY: ENet copies the initialized AF_INET address during creation.
        let host = unsafe {
            assert_eq!(enet_initialize(), 0);
            NonNull::new(enet_host_create(AF_INET, &local, 1, 0, 0, 0)).unwrap_or_else(|| {
                enet_deinitialize();
                panic!("cannot create loopback control socket")
            })
        };
        Self {
            protocol,
            host,
            peer: None,
            started: [false; 2],
            keys: 0,
            mouse: Vec::new(),
            gamepad: Vec::new(),
        }
    }

    pub fn port(&self) -> u16 {
        // SAFETY: creation populated the bound socket address in this live host.
        let addr = unsafe { &self.host.as_ref().address };
        assert_eq!(addr.ip, [127, 0, 0, 1]);
        assert_ne!(addr.port, 0);
        u16::from_be(addr.port)
    }

    pub fn poll(&mut self) {
        let mut event = Event::default();
        // SAFETY: the host is exclusively serviced here. Each RECEIVE event transfers
        // a valid packet to us. Copy bounded mouse frames before destroying it.
        unsafe {
            assert!(enet_host_service(self.host.as_ptr(), &mut event, 1) >= 0);
            match event.kind {
                0 => (),
                1 => self.peer = NonNull::new(event.peer),
                2 => self.peer = None,
                3 => {
                    let packet = event.packet.as_ref().expect("missing ENet packet");
                    if packet.len >= 2 && !packet.data.is_null() {
                        let kind = u16::from_le_bytes([*packet.data, *packet.data.add(1)]);
                        match (self.protocol, kind, packet.len, event.channel) {
                            (Protocol::SeparateInput, 0x0305, 4, _) => self.started[0] = true,
                            (Protocol::SeparateInput, 0x0307, 3, _) => self.started[1] = true,
                            // Gen7 input: type + size + auth tag + 14-byte NV_KEYBOARD_PACKET.
                            // Startup mouse and haptics packets have different lengths.
                            (Protocol::SeparateInput, 0x0206, 36, 2) => self.keys += 1,
                            // Gen7.1.431: encrypted outer header (8), tag (16) and
                            // secondary header (4) plus start payloads or keyboard.
                            (Protocol::EncryptedControl, 1, 30, _) => self.started[0] = true,
                            (Protocol::EncryptedControl, 1, 29, _) => self.started[1] = true,
                            (Protocol::EncryptedControl, 1, 42, 2) => self.keys += 1,
                            // Player one, 28 bytes of framing + NV_MULTI_CONTROLLER_PACKET.
                            (Protocol::EncryptedControl, 1, 62, 0x10) => {
                                self.gamepad.push(std::time::Instant::now());
                            }
                            (Protocol::SeparateInput, 0x0206, 31 | 34, 3)
                            | (Protocol::EncryptedControl, 1, 37 | 40, 3) => {
                                self.mouse.push(
                                    std::slice::from_raw_parts(packet.data, packet.len).to_vec(),
                                );
                            }
                            _ => (),
                        }
                    }
                    enet_packet_destroy(event.packet);
                }
                code => panic!("ENet service failed: {code}"),
            }
        }
    }

    pub fn terminate(&mut self) {
        let peer = self.peer.take().expect("client has disconnected");
        if self.protocol == Protocol::EncryptedControl {
            // SAFETY: this connected peer belongs to our live host.
            unsafe {
                enet_peer_disconnect(peer.as_ptr(), 0);
            }
            return;
        }
        // Short Gen7 termination message with SERVER_TERMINATED_INTENDED.
        let payload = [0, 1, 0, 1];
        // SAFETY: CONNECT supplied this peer, which remains live until disconnect.
        // The packet copies the payload. Ownership transfers only on successful send.
        unsafe {
            let packet = enet_packet_create(payload.as_ptr(), payload.len(), 1);
            assert!(!packet.is_null());
            if enet_peer_send(peer.as_ptr(), 0, packet) != 0 {
                enet_packet_destroy(packet);
                panic!("could not send termination");
            }
            enet_host_flush(self.host.as_ptr());
        }
    }
}

impl Drop for Control {
    fn drop(&mut self) {
        // SAFETY: unique owner of the host and one matching ENet initialization.
        unsafe {
            enet_host_destroy(self.host.as_ptr());
            enet_deinitialize();
        }
    }
}
