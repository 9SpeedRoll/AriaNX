use super::*;
use std::{
    net::Shutdown,
    sync::atomic::{AtomicUsize, Ordering},
    time::Instant,
};

fn link() -> Link {
    Link {
        nonce: 41,
        peer: 77,
        base: 47989,
    }
}

#[test]
fn envelope_rejects_stale_truncated_and_invalid_packets() {
    let mut data = [0; MAX];
    let mut packet = Writer::new(&mut data, link(), 5).unwrap();
    assert!(packet.put(UDP, 0, &[1; 27]));
    let n = packet.finish();
    assert_eq!(n, 65); // short transfer even at full speed
    assert_eq!(decode(&data[..n]).unwrap().0, link());
    assert!(decode(&data[..n - 2]).is_err());
    let mut pc = Host::new(link()).unwrap();
    assert!(pc.receive(&data[..n]).is_err());
    data[32] = 255;
    assert!(decode(&data[..n]).is_err());
    for base in [0, 1028, 65515, u16::MAX] {
        assert!(Host::new(Link { base, ..link() }).is_err());
    }
    for (op, id, payload) in [(OPEN, 1, 3), (UDP, 6, 0), (OPEN, 0, 0)] {
        let mut packet = Writer::new(&mut data, link(), 0).unwrap();
        assert!(packet.put(op, id, &[payload]));
        let n = packet.finish();
        assert!(decode(&data[..n]).is_err());
    }
}

const TIMEOUT: Duration = Duration::from_secs(2);

// Allocate disjoint 32-port test slots below OS dynamic ephemeral ranges
// (Linux >= 32768, Windows/macOS >= 49152) and below default GameStream 47989.
// Relay binds [base - 5 ..= base + 21]; each slot also reserves a sentinel
// listener at base + 22 for the lifetime of Pair so concurrent test threads or
// processes cannot steal a port during Device::reset() -> rebind checks.
const SLOT_ORIGIN: u16 = 20_000;
const SLOT_STRIDE: u16 = 32;
const SLOT_COUNT: usize = 375; // 20_000..32_000
const SLOT_GUARD_OFFSET: u16 = 22;
static NEXT_SLOT: AtomicUsize = AtomicUsize::new(0);

struct Pair {
    pc: Host,
    sw: Device,
    down: [u8; MAX],
    up: [u8; MAX],
    // Kept last so relay sockets close before the slot reservation is released.
    _guard: TcpListener,
}

impl Pair {
    fn new() -> Self {
        let seed = (std::process::id() as usize)
            .wrapping_mul(37)
            .wrapping_add(NEXT_SLOT.fetch_add(1, Ordering::Relaxed));
        for step in 0..SLOT_COUNT {
            let slot = (seed + step) % SLOT_COUNT;
            let base = SLOT_ORIGIN + (slot as u16) * SLOT_STRIDE;
            let Ok(guard) = TcpListener::bind((LOCAL, base + SLOT_GUARD_OFFSET)) else {
                continue;
            };
            let mut pair = Self {
                pc: Host::new(Link { base, ..link() }).unwrap(),
                sw: Device::default(),
                down: [0; MAX],
                up: [0; MAX],
                _guard: guard,
            };
            let n = pair.pc.send(&mut pair.down).unwrap();
            if let Ok(n) = pair.sw.exchange(&pair.down[..n], &mut pair.up) {
                pair.pc.receive(&pair.up[..n]).unwrap();
                return pair;
            }
        }
        panic!("could not open test loopback ports");
    }
    fn exchange(&mut self) {
        let n = self.pc.send(&mut self.down).unwrap();
        let n = self.sw.exchange(&self.down[..n], &mut self.up).unwrap();
        self.pc.receive(&self.up[..n]).unwrap();
    }
    fn until<T>(&mut self, mut f: impl FnMut(&mut Self) -> Option<T>) -> T {
        let start = Instant::now();
        loop {
            self.exchange();
            if let Some(t) = f(self) {
                return t;
            }
            assert!(start.elapsed() < TIMEOUT, "relay stalled");
            std::thread::yield_now();
        }
    }
    fn server(&mut self, i: usize) -> TcpListener {
        let server = TcpListener::bind((LOCAL, 0)).unwrap();
        server.set_nonblocking(true).unwrap();
        self.pc.relay.tcp_ports[i] = server.local_addr().unwrap().port();
        server
    }
    fn client(&self, i: usize) -> TcpStream {
        let port = self.sw.session.as_ref().unwrap().relay.tcp_ports[i];
        let socket = TcpStream::connect((LOCAL, port)).unwrap();
        socket.set_read_timeout(Some(TIMEOUT)).unwrap();
        socket.set_write_timeout(Some(TIMEOUT)).unwrap();
        socket
    }
    fn udp(&mut self, i: usize) -> (UdpSocket, UdpSocket) {
        let host = UdpSocket::bind((LOCAL, 0)).unwrap();
        let client = UdpSocket::bind((LOCAL, 0)).unwrap();
        for socket in [&client, &host] {
            socket.set_read_timeout(Some(TIMEOUT)).unwrap();
        }
        self.pc.relay.udp_ports[i] = host.local_addr().unwrap().port();
        let port = self.sw.session.as_ref().unwrap().relay.udp_ports[i];
        client.connect((LOCAL, port)).unwrap();
        client.send(b"PING").unwrap();
        self.exchange();
        let mut ping = [0; 4];
        let (_, from) = host.recv_from(&mut ping).unwrap();
        assert_eq!(&ping, b"PING");
        host.connect(from).unwrap();
        (client, host)
    }
}

#[test]
#[cfg(any(windows, target_os = "horizon"))]
fn zero_timeout_snapshot_ignores_idle_sockets_and_new_accepts_until_repolled() {
    let mut pair = Pair::new();
    let relay = &pair.sw.session.as_ref().unwrap().relay;
    let idle = Readiness::snapshot(relay).unwrap();
    let mut client = pair.client(1);
    client.write_all(b"GET /serverinfo").unwrap();
    let udp = UdpSocket::bind((LOCAL, 0)).unwrap();
    udp.send_to(b"input", (LOCAL, relay.udp_ports[1])).unwrap();
    let ready = Readiness::snapshot(relay).unwrap();
    for i in 0..3 {
        assert!(!idle.listener(i).unwrap());
        assert_eq!(ready.listener(i).unwrap(), i == 1);
    }
    for i in 0..6 {
        assert!(!idle.lane(i).unwrap());
        assert_eq!(ready.lane(i).unwrap(), i == 1);
    }
    // Newly accepted sockets did not participate in that poll. USB OPEN can
    // go out immediately while the read waits for the next transaction.
    assert!(!ready.stream(0).unwrap());
    let relay = &mut pair.sw.session.as_mut().unwrap().relay;
    let mut w = Writer::new(&mut pair.up, pair.pc.link, 1).unwrap();
    relay.produce(&mut w).unwrap();
    assert_eq!(w.b[HEAD], OPEN);
    let next = Readiness::snapshot(relay).unwrap();
    assert!(!next.listener(1).unwrap());
    assert!(!next.lane(1).unwrap());
    assert!(next.stream(0).unwrap());
    let mut w = Writer::new(&mut pair.up, pair.pc.link, 2).unwrap();
    relay.produce(&mut w).unwrap();
    assert_eq!(w.b[HEAD], DATA);
    assert!(!Readiness::snapshot(relay).unwrap().stream(0).unwrap());
}

#[test]
fn failed_listener_is_reported_but_a_dropped_peer_is_retryable() {
    for kind in [
        WouldBlock,
        io::ErrorKind::Interrupted,
        io::ErrorKind::ConnectionAborted,
    ] {
        assert!(accept_result(Err(kind.into())).unwrap().is_none());
    }
    let failure = io::Error::from_raw_os_error(24);
    assert_eq!(
        accept_result(Err(failure)).unwrap_err().raw_os_error(),
        Some(24)
    );
}

#[test]
fn loopback_http_and_stream_datagrams_both_directions() {
    let mut pair = Pair::new();
    let server = pair.server(0);
    let mut client = pair.client(0);
    client.write_all(b"GET /serverinfo").unwrap();
    let (player, game) = pair.udp(0);
    let mut host = pair.until(|_| server.accept().ok().map(|v| v.0));
    host.set_nonblocking(false).unwrap();
    host.set_read_timeout(Some(TIMEOUT)).unwrap();
    // The local server can accept before the connector reports success.
    pair.until(|p| {
        let stream = p.pc.relay.streams.first()?;
        (matches!(stream.socket, Socket::Ready(_)) && stream.pending.is_empty()).then_some(())
    });
    let mut b = [0; 15];
    host.read_exact(&mut b).unwrap();
    assert_eq!(&b, b"GET /serverinfo");
    game.send(b"video").unwrap();
    game.send(b"frame2").unwrap();
    host.write_all(&[9; 24000]).unwrap();
    for _ in 0..8 {
        pair.exchange();
    }
    let mut bytes = [0; 24000];
    client.read_exact(&mut bytes).unwrap();
    assert_eq!(bytes, [9; 24000]);
    let stats = pair.sw.tcp_stats();
    assert_eq!(stats.accepted, 1);
    assert_eq!(stats.read_bytes, 15);
    assert_eq!(stats.written_bytes, 24000);
    assert_eq!(stats.resets, 0);
    assert_eq!(stats.last_error, None);
    for payload in [&b"video"[..], b"frame2"] {
        let (n, from) = player.recv_from(&mut b).unwrap();
        assert_eq!(from.port(), pair.pc.link.base + 9);
        assert_eq!(&b[..n], payload);
    }
    assert!(pair.pc.receive(&pair.up).is_err());
    let tcp_ports = [
        pair.pc.link.base,
        pair.pc.link.base - 5,
        pair.pc.link.base + 21,
    ];
    for port in tcp_ports {
        assert!(
            TcpListener::bind((LOCAL, port)).is_err(),
            "expected listener on port {port} to be held before reset()"
        );
    }
    pair.sw.reset();
    assert_eq!(pair.sw.tcp_stats().accepted, 0);
    assert!(pair.sw.exchange(&pair.down, &mut pair.up).is_err());
    for port in tcp_ports {
        assert!(
            TcpListener::bind((LOCAL, port)).is_ok(),
            "expected reset() to release listener on port {port}"
        );
    }
}

#[test]
fn stalled_open_cannot_hold_up_input_and_failure_stays_local() {
    let mut pair = Pair::new();
    let (control, pad) = pair.udp(1);
    let (tx, jobs) = std::sync::mpsc::sync_channel(1);
    pair.pc.relay.connector = Some(tx);
    let mut client = pair.client(1);
    client.write_all(b"pending").unwrap();
    client.shutdown(Shutdown::Write).unwrap();
    pair.exchange();
    let (port, reply) = jobs.try_recv().unwrap();
    assert_eq!(port, pair.pc.link.base - 5);
    for i in 0..4 {
        control.send(&[i]).unwrap();
        pair.exchange();
        let mut b = [0];
        assert_eq!(pad.recv(&mut b).unwrap(), 1);
        assert_eq!(b[0], i);
    }
    assert_eq!(&pair.pc.relay.streams[0].pending, b"pending");
    reply
        .send(Err(io::ErrorKind::ConnectionRefused.into()))
        .unwrap();
    pair.until(|p| {
        (p.pc.relay.streams.is_empty() && p.sw.session.as_ref().unwrap().relay.streams.is_empty())
            .then_some(())
    });
    assert_eq!(pair.sw.link(), Some(pair.pc.link));
    let stats = pair.sw.tcp_stats();
    assert_eq!(stats.resets, 1);
    assert_eq!(stats.last_stage, "peer");
    assert_eq!(stats.last_error, Some(io::ErrorKind::ConnectionReset));
}

#[test]
fn quiet_media_returns_to_heartbeat_then_accepts_a_different_player() {
    let mut pair = Pair::new();
    let (old, _game) = pair.udp(0);
    assert!(pair.pc.streaming());
    assert!(!pair.pc.idle());
    let now = Instant::now();
    let future = now + Duration::from_secs(5);
    pair.pc.relay.expire(future);
    pair.sw.session.as_mut().unwrap().relay.expire(future);
    assert!(pair.pc.idle());
    assert!(!pair.pc.streaming());
    assert!(pair.pc.relay.lanes[0].is_none());
    let old_lane = &pair.sw.session.as_ref().unwrap().relay.lanes[0];
    assert!(old_lane.as_ref().unwrap().peer.is_none());
    let (new, game) = pair.udp(0);
    assert_ne!(old.local_addr().unwrap(), new.local_addr().unwrap());
    assert!(pair.pc.streaming());
    game.send(b"first").unwrap();
    pair.exchange();
    let mut b = [0; 5];
    assert_eq!(new.recv(&mut b).unwrap(), b.len());
    assert_eq!(&b, b"first");
}

#[test]
fn new_hello_releases_old_session_and_stale_data_cannot_follow() {
    let mut pair = Pair::new();
    let old = pair.pc.link;
    let server = pair.server(0);
    let _first = pair.client(0);
    let _remote = pair.until(|_| server.accept().ok());
    let (old_player, _game) = pair.udp(0);
    let n = Writer::new(&mut pair.down, old, 0).unwrap().finish();
    assert!(pair.sw.exchange(&pair.down[..n], &mut pair.up).is_err());
    assert_eq!(pair.sw.session.as_ref().unwrap().relay.streams.len(), 1);
    old_player.send(b"stale").unwrap();
    let _unaccepted = pair.client(1);
    let next = Link {
        nonce: old.nonce + 1,
        ..old
    };
    pair.pc = Host::new(next).unwrap();
    pair.exchange();
    assert_eq!(pair.sw.link(), Some(next));
    assert_eq!(pair.sw.tcp_stats().accepted, 0);
    let device = &pair.sw.session.as_ref().unwrap().relay;
    assert!(device.streams.is_empty());
    assert!(device.lanes.iter().flatten().all(|l| l.peer.is_none()));
    let mut stale = Writer::new(&mut pair.down, old, pair.pc.seq).unwrap();
    stale.put(UDP, 0, b"old");
    let n = stale.finish();
    assert!(pair.sw.exchange(&pair.down[..n], &mut pair.up).is_err());
    let (_player, _game) = pair.udp(0);
    let server = pair.server(0);
    let _client = pair.client(0);
    let _remote = pair.until(|_| server.accept().ok());
}

#[test]
fn concurrent_tls_records_half_close_and_control_during_video_bursts() {
    let mut pair = Pair::new();
    let (control, pad) = pair.udp(1);
    let (video, encoder) = pair.udp(0);
    let (audio, sound) = pair.udp(2);
    let mut connections = vec![];
    for i in [0, 1, 2] {
        let server = pair.server(i);
        let mut client = pair.client(i);
        client.write_all(&[i as u8; 16000]).unwrap();
        client.shutdown(Shutdown::Write).unwrap();
        let mut host = pair.until(|_| server.accept().ok().map(|v| v.0));
        host.set_nonblocking(false).unwrap();
        host.set_read_timeout(Some(TIMEOUT)).unwrap();
        host.write_all(&[i as u8 + 10; 24000]).unwrap();
        host.shutdown(Shutdown::Write).unwrap();
        connections.push((client, host));
    }
    for cycle in 0..8u8 {
        for n in 0..4 {
            encoder.send(&[cycle * 4 + n; 1400]).unwrap();
        }
        sound.send(&[cycle; 200]).unwrap();
        control.send(&[cycle; 48]).unwrap();
        pair.exchange();
        let mut b = [0; 1600];
        assert_eq!(pad.recv(&mut b).unwrap(), 48);
        assert_eq!(b[0], cycle);
        assert_eq!(audio.recv(&mut b).unwrap(), 200);
        assert_eq!(b[0], cycle);
        for n in 0..4 {
            assert_eq!(video.recv(&mut b).unwrap(), 1400);
            assert_eq!(b[0], cycle * 4 + n);
        }
    }
    pair.until(|p| {
        (p.pc.relay.streams.is_empty() && p.sw.session.as_ref().unwrap().relay.streams.is_empty())
            .then_some(())
    });
    for (i, (mut client, mut host)) in connections.into_iter().enumerate() {
        let mut b = vec![];
        host.read_to_end(&mut b).unwrap();
        assert_eq!(b, vec![i as u8; 16000]);
        b.clear();
        client.read_to_end(&mut b).unwrap();
        assert_eq!(b, vec![i as u8 + 10; 24000]);
    }
}

#[test]
fn keyframe_burst_packs_past_old_cap_and_loses_zero_datagrams() {
    let mut pair = Pair::new();
    let (video, encoder) = pair.udp(0);
    let (control, pad) = pair.udp(1);
    video.set_nonblocking(true).unwrap();
    // 240 * 1064 B (~255 KiB, matching recovery keyframes from butterpollo.log).
    // With 16352 B payload room and 1069 B per framed packet, 15 fit per
    // transfer (old DATAGRAM + 5 headroom check stopped at 12, since
    // 16352 - 11*1069 = 4593 >= 4101). Leave 317 B tail unpolled on lane 0
    // so no wasted trailing recv_from()/memcpy occurs.
    const COUNT: usize = 240;
    const SIZE: usize = 1064;
    for seq in 0..COUNT {
        let mut pkt = [0u8; SIZE];
        pkt[..4].copy_from_slice(&(seq as u32).to_le_bytes());
        pkt[4] = (seq & 0xff) as u8;
        assert_eq!(encoder.send(&pkt).unwrap(), SIZE);
    }
    let mut received = Vec::with_capacity(COUNT);
    let mut buf = [0u8; 2048];
    let mut exchanges = 0usize;
    while received.len() < COUNT {
        // Send a control packet mid-burst to verify priority over video.
        if exchanges == 3 {
            control.send(b"CTL!").unwrap();
        }
        pair.exchange();
        if exchanges == 3 {
            let mut cbuf = [0u8; 16];
            assert_eq!(pad.recv(&mut cbuf).unwrap(), 4);
            assert_eq!(&cbuf[..4], b"CTL!");
        }
        exchanges += 1;
        loop {
            match video.recv_from(&mut buf) {
                Ok((n, _)) => {
                    assert_eq!(n, SIZE);
                    let seq = u32::from_le_bytes(buf[..4].try_into().unwrap()) as usize;
                    assert_eq!(buf[4], (seq & 0xff) as u8);
                    received.push(seq);
                }
                Err(e) if e.kind() == WouldBlock => break,
                Err(e) => panic!("unexpected video recv error: {e}"),
            }
        }
        assert!(exchanges < 32, "burst took too many exchanges: {exchanges}");
    }
    let expected: Vec<usize> = (0..COUNT).collect();
    assert_eq!(received, expected);
    let pc_udp = pair.pc.udp_stats();
    let sw_udp = pair.sw.udp_stats();
    assert_eq!(pc_udp.drop_total(), 0);
    assert_eq!(sw_udp.drop_total(), 0);
    assert_eq!(pc_udp.max_batch, 15);
    assert_eq!(pc_udp.stashed_datagrams, 0);
    assert_eq!(sw_udp.sent_datagrams as usize, COUNT);
    assert!(
        exchanges <= 18,
        "expected <=18 exchanges with 15-pkt packing, got {exchanges}"
    );
}

#[test]
fn stashed_datagram_flushes_without_new_reads_and_clears_on_restart_and_expire() {
    let mut pair = Pair::new();
    let (video, encoder) = pair.udp(0);
    // 1360 B packets: 11 * 1365 = 15015 B leaves 1337 B (>= 1029 min_room,
    // < 1365 framed packet), exercising the lane.pending overflow stash.
    const SIZE: usize = 1360;
    for seq in 0..12u32 {
        let mut pkt = [0u8; SIZE];
        pkt[..4].copy_from_slice(&seq.to_le_bytes());
        encoder.send(&pkt).unwrap();
    }
    pair.exchange();
    assert_eq!(pair.pc.udp_stats().stashed_datagrams, 1);
    assert_eq!(pair.pc.relay.lanes[0].as_ref().unwrap().pending.len(), SIZE);
    let mut buf = [0u8; 2048];
    for seq in 0..11u32 {
        let (n, _) = video.recv_from(&mut buf).unwrap();
        assert_eq!(n, SIZE);
        assert_eq!(u32::from_le_bytes(buf[..4].try_into().unwrap()), seq);
    }
    // Second exchange flushes seq=11 with zero new UDP sends.
    pair.exchange();
    let (n, _) = video.recv_from(&mut buf).unwrap();
    assert_eq!(n, SIZE);
    assert_eq!(u32::from_le_bytes(buf[..4].try_into().unwrap()), 11);
    assert!(pair.pc.relay.lanes[0].as_ref().unwrap().pending.is_empty());

    // Stash again and verify restart() discards the pending datagram.
    for seq in 0..12u32 {
        let mut pkt = [0u8; SIZE];
        pkt[..4].copy_from_slice(&(100 + seq).to_le_bytes());
        encoder.send(&pkt).unwrap();
    }
    pair.exchange();
    assert!(!pair.pc.relay.lanes[0].as_ref().unwrap().pending.is_empty());
    pair.pc.relay.restart().unwrap();
    assert!(pair.pc.relay.lanes[0].as_ref().unwrap().pending.is_empty());
    assert_eq!(pair.pc.udp_stats().stashed_datagrams, 0);

    // Stash on the device side and verify expire() clears pending.
    let dev = &mut pair.sw.session.as_mut().unwrap().relay;
    dev.lanes[0]
        .as_mut()
        .unwrap()
        .pending
        .extend_from_slice(b"stale");
    dev.last_udp = Some(Instant::now());
    dev.expire(Instant::now() + Duration::from_secs(5));
    assert!(dev.lanes[0].as_ref().unwrap().pending.is_empty());
}

#[test]
fn oversized_udp_datagram_is_counted_without_blocking_following_packet() {
    let mut pair = Pair::new();
    let (video, encoder) = pair.udp(0);
    let oversized = [0xabu8; DATAGRAM + 1];
    encoder.send(&oversized).unwrap();
    encoder.send(b"ok").unwrap();
    pair.exchange();
    assert_eq!(pair.pc.udp_stats().dropped_oversized, 1);
    let mut buf = [0u8; 64];
    let (n, _) = video.recv_from(&mut buf).unwrap();
    assert_eq!(&buf[..n], b"ok");
}

#[test]
fn tcp_makes_bounded_progress_during_saturated_video_burst() {
    let mut pair = Pair::new();
    let server = pair.server(0);
    let mut client = pair.client(0);
    let mut host = pair.until(|_| server.accept().ok().map(|v| v.0));
    host.set_nonblocking(false).unwrap();
    host.set_read_timeout(Some(TIMEOUT)).unwrap();
    // Wait until the PC-side stream is ready before starting the burst.
    pair.until(|p| {
        let s = p.pc.relay.streams.first()?;
        matches!(s.socket, Socket::Ready(_)).then_some(())
    });
    let (video, encoder) = pair.udp(0);
    video.set_nonblocking(true).unwrap();
    const PAYLOAD: usize = 24_000;
    host.write_all(&[0x5au8; PAYLOAD]).unwrap();
    host.shutdown(Shutdown::Write).unwrap();
    let mut vbuf = [0u8; 2048];
    let mut tcp_rx = Vec::with_capacity(PAYLOAD);
    client.set_nonblocking(true).unwrap();
    let mut tbuf = [0u8; 8192];
    for cycle in 0..10 {
        for _ in 0..20 {
            encoder.send(&[cycle as u8; 1064]).unwrap();
        }
        pair.exchange();
        while video.recv_from(&mut vbuf).is_ok() {}
        while let Ok(n) = client.read(&mut tbuf) {
            if n == 0 {
                break;
            }
            tcp_rx.extend_from_slice(&tbuf[..n]);
        }
    }
    assert_eq!(
        tcp_rx.len(),
        PAYLOAD,
        "TCP starved during video burst: got {}/{PAYLOAD} bytes",
        tcp_rx.len()
    );
    assert!(tcp_rx.iter().all(|&b| b == 0x5a));
}

#[test]
fn batched_udp_delivery_handles_full_partial_and_fallback_without_duplicates() {
    let sink = UdpSocket::bind((LOCAL, 0)).unwrap();
    sink.set_nonblocking(true).unwrap();
    let addr = sink.local_addr().unwrap();
    let sender = UdpSocket::bind((LOCAL, 0)).unwrap();
    sender.set_nonblocking(true).unwrap();

    let payloads: [&[u8]; 5] = [b"pkt0", b"pkt1", b"pkt2", b"pkt3", b"pkt4"];

    // Partial prefix acceptance (2 of 5): prefix is never retried, suffix falls
    // back to send_to in exact order.
    let mut stats = UdpStats::default();
    let mut batched_seen = Vec::new();
    send_udp_batch_with(&sender, addr, &payloads, &mut stats, |sock, port, batch| {
        assert_eq!(port, addr.port());
        for &p in &batch[..2] {
            batched_seen.push(p.to_vec());
            sock.send_to(p, addr).unwrap();
        }
        2
    });
    assert_eq!(batched_seen, vec![b"pkt0".to_vec(), b"pkt1".to_vec()]);
    assert_eq!(stats.sent_datagrams, 5);
    assert_eq!(stats.batched_sends, 1);
    assert_eq!(stats.batched_datagrams, 2);
    assert_eq!(stats.drop_total(), 0);

    let mut received = Vec::new();
    let mut buf = [0u8; 32];
    while let Ok((n, _)) = sink.recv_from(&mut buf) {
        received.push(buf[..n].to_vec());
    }
    assert_eq!(
        received,
        payloads.iter().map(|p| p.to_vec()).collect::<Vec<_>>()
    );

    // Unavailable (-1), transient (-2), zero (0), and out-of-range (99) all fall
    // back cleanly to send_to for every packet without corrupting counters.
    for rc in [-1, -2, 0, 99] {
        let mut s = UdpStats::default();
        send_udp_batch_with(&sender, addr, &payloads[..3], &mut s, |_, _, _| rc);
        assert_eq!(s.sent_datagrams, 3);
        assert_eq!(s.batched_sends, 0);
        assert_eq!(s.batched_datagrams, 0);
        for expected in &payloads[..3] {
            let (n, _) = sink.recv_from(&mut buf).unwrap();
            assert_eq!(&buf[..n], *expected);
        }
    }
}

#[test]
fn video_rtp_sequence_tracker_isolates_gaps_wrap_and_ignores_pings() {
    fn rtp(seq: u16) -> [u8; 40] {
        let mut p = [0u8; 40];
        p[0] = 0x90;
        p[1] = 0x00;
        p[2..4].copy_from_slice(&seq.to_be_bytes());
        p
    }

    let mut tracker = RtpSeqTracker::default();
    assert_eq!(tracker.observe(b"PING"), (0, 0));
    assert_eq!(tracker.observe(&[0u8; 20]), (0, 0));

    // Encrypted video IVs (including frame 144's 0x00000090 LE counter and
    // random 0x90 0x00 collisions) must never arm or emit bogus gaps.
    let mut enc_frame_144 = [0u8; 64];
    enc_frame_144[0] = 0x90;
    for _ in 0..10 {
        assert_eq!(tracker.observe(&enc_frame_144), (0, 0));
    }
    let enc_random = [0x11u8; 64];
    assert_eq!(tracker.observe(&rtp(100)), (0, 0));
    assert_eq!(tracker.observe(&rtp(101)), (0, 0));
    assert_eq!(tracker.observe(&enc_random), (0, 0));
    assert_eq!(tracker.observe(&rtp(102)), (0, 0)); // candidate was cleared
    tracker.reset();

    // In-order across u16 wraparound + minor out-of-order within 63 slots -> 0 gaps.
    let mut total_pkts = 0;
    let mut total_gaps = 0;
    for seq in [65534u16, 65535, 0, 2, 1, 3] {
        let (p, g) = tracker.observe(&rtp(seq));
        total_pkts += p;
        total_gaps += g;
    }
    assert_eq!(total_pkts, 6);
    assert_eq!(total_gaps, 0);

    // Mid-stream SS_PING keepalive must not reset tracking.
    assert_eq!(tracker.observe(&[0u8; 20]), (0, 0));

    // Drop seq 4 and 5, then advance past the 64-slot window -> exactly 2 gaps.
    for seq in 6u16..75 {
        let (_, g) = tracker.observe(&rtp(seq));
        total_gaps += g;
    }
    assert_eq!(total_gaps, 2);

    // Rapid stream restart (<2 s) to a new random sequence space re-locks in
    // 3 packets with 0 bogus gaps, and still detects later loss in the new stream.
    let mut restart_gaps = 0;
    for seq in (40_000u16..40_080).filter(|&s| s != 40_005) {
        let (_, g) = tracker.observe(&rtp(seq));
        restart_gaps += g;
    }
    assert_eq!(restart_gaps, 1);

    // End-to-end through Relay: PC ingress & Switch delivery both see the gap,
    // and Windows socket buffer grants are read back on video lane 0.
    let mut pair = Pair::new();
    let (video, encoder) = pair.udp(0);
    video.set_nonblocking(true).unwrap();
    for seq in (0u16..72).filter(|&s| s != 3 && s != 4) {
        encoder.send(&rtp(seq)).unwrap();
    }
    for _ in 0..8 {
        pair.exchange();
        let mut buf = [0u8; 64];
        while video.recv_from(&mut buf).is_ok() {}
    }
    let pc = pair.pc.udp_stats();
    let sw = pair.sw.udp_stats();
    assert_eq!(pc.video_rtp_packets, 70);
    assert_eq!(sw.video_rtp_packets, 70);
    assert_eq!(pc.video_rtp_gaps, 2);
    assert_eq!(sw.video_rtp_gaps, 2);
    #[cfg(windows)]
    {
        assert!(
            pc.video_rcvbuf >= 512 * 1024,
            "pc rcvbuf={}",
            pc.video_rcvbuf
        );
        assert!(
            sw.video_sndbuf >= 512 * 1024,
            "sw sndbuf={}",
            sw.video_sndbuf
        );
    }

    // Idle open TCP stream must NOT reduce video packing below 15 packets.
    let server = pair.server(0);
    let _client = pair.client(0);
    let _host = pair.until(|_| server.accept().ok().map(|v| v.0));
    pair.until(|p| {
        let s = p.pc.relay.streams.first()?;
        matches!(s.socket, Socket::Ready(_)).then_some(())
    });
    let packed_before = pair.pc.udp_stats().packed_datagrams;
    for _ in 0..20 {
        encoder.send(&[0x33u8; 1064]).unwrap();
    }
    pair.exchange();
    assert_eq!(pair.pc.udp_stats().packed_datagrams - packed_before, 15);
    let mut drain = [0u8; 2048];
    while video.recv_from(&mut drain).is_ok() {}

    // Missing peer is counted separately from transport errors.
    let dev = &mut pair.sw.session.as_mut().unwrap().relay;
    dev.restart().unwrap();
    #[cfg(windows)]
    assert!(dev.udp_stats.video_sndbuf >= 512 * 1024);
    dev.datagram_batch(0, &[&rtp(100), &rtp(101)]).unwrap();
    assert_eq!(dev.udp_stats.dropped_no_peer, 2);
    assert_eq!(dev.udp_stats.drop_total(), 0);
}
