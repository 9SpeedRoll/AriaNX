//! The production worker loop, exchanging encrypted packets with a second
//! engine over real UDP sockets on this machine.
use super::*;
use artemis_remote::ports::{Mapping, Protocol};
use std::{ffi::c_void, sync::atomic::AtomicBool};
use tsnx_core::crypto::x25519_public;

// The same C entry points Moonlight uses.
extern "C" {
    fn tsnx_pipe_open(port: u16, kind: u8) -> *const c_void;
    fn tsnx_pipe_send(q: *const c_void, data: *const u8, len: usize) -> i32;
    fn tsnx_video_read(q: *const c_void, data: *mut u8, len: i32, timeout: i32) -> i32;
    fn tsnx_video_close(q: *const c_void);
}

const IP: [Ipv4Addr; 2] = [Ipv4Addr::new(100, 64, 0, 1), Ipv4Addr::new(100, 64, 0, 2)];
const NODE: [[u8; 32]; 2] = [[2; 32], [12; 32]];
const DISCO: [[u8; 32]; 2] = [[3; 32], [13; 32]];

fn hex(key: [u8; 32]) -> String {
    let key = x25519_public(&key);
    key.iter().map(|b| format!("{b:02x}")).collect()
}

/// Side 0 is the client under test. Side 1 is the game host.
fn map(side: usize) -> Vec<u8> {
    let peer = 1 - side;
    format!(
        r#"{{"Node":{{"Addresses":["{}/32"]}},
        "PacketFilter":[{{"SrcIPs":["*"],"DstPorts":[{{"IP":"*","Ports":{{"First":0,"Last":65535}}}}]}}],
        "Peers":[{{"ID":42,"StableID":"pc","Name":"game","Online":true,
        "Key":"nodekey:{}","DiscoKey":"discokey:{}",
        "Addresses":["{ip}/32"],"AllowedIPs":["{ip}/32"]}}]}}"#,
        IP[side],
        hex(NODE[peer]),
        hex(DISCO[peer]),
        ip = IP[peer],
    )
    .into_bytes()
}

// Same contract as artemis_tsnx_wait_udp: ready, or 0 after one millisecond.
// The Windows timer is too coarse to stand in for the Switch poll.
fn poll_1ms(socket: &UdpSocket) -> i32 {
    let start = Instant::now();
    while start.elapsed() < Duration::from_millis(1) {
        match socket.peek_from(&mut [0; 2048]) {
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => std::thread::yield_now(),
            _ => return 1,
        }
    }
    0
}

/// Captured busy turns on a Switch averaged about 4.2 ms per full socket read.
fn slow_batch(socket: &UdpSocket, buf: &mut [u8]) -> i32 {
    let start = Instant::now();
    let n = crate::transport::replay::desktop_batch(socket, buf);
    let cost = Duration::from_micros(350 + 3850 * n.max(0) as u64 / 16);
    while start.elapsed() < cost {
        thread::yield_now();
    }
    n
}

/// RTP timestamp in 90 kHz ticks and data packets per frame.
type Frames = Vec<(u64, u32)>;

struct Outcome {
    /// Queued by Moonlight to received by the host's UDP socket.
    input_us: Vec<u64>,
    /// Time spent inside the call on Moonlight's input thread.
    call_us: Vec<u64>,
    reordered: usize,
    video_us: Vec<u64>,
    video_sent: usize,
    gap_us: Vec<u64>,
    /// Sent between receive batches, then by the sender thread.
    early: [usize; 2],
}

fn free_port() -> u16 {
    let s = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    s.local_addr().unwrap().port()
}

fn session(immediate: bool, slow: bool, frames: &Frames, inputs: usize, gap: Duration) -> Outcome {
    let clock = Instant::now();
    let us = move || clock.elapsed().as_micros() as u64;
    let host_socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    host_socket.set_nonblocking(true).unwrap();
    let mut d = super::tests::fixture();
    d.test_worker_only = !immediate;
    d.network.test_control_after_turn = !immediate;
    d.network.test_batch = Some(if slow {
        slow_batch
    } else {
        crate::transport::replay::desktop_batch
    });
    d.network.test_poll = Some(poll_1ms);
    let early = Arc::clone(&d.network.test_early_sends);
    let full = map(0);
    d.engine.fixture_map(&full).unwrap();
    assert!(d.update(&full));
    let peers = d.snapshots.lock().unwrap().latest.take().unwrap().peers;
    let target = Routes::Tailscale(&peers)
        .resolve(&IP[1].to_string(), None)
        .unwrap();
    d.network
        .advertise(&mut d.engine, true, Tick::from_nanos(0));
    let port = d.network.direct_socket().unwrap().local_addr().unwrap();
    let client = SocketAddr::from((Ipv4Addr::LOCALHOST, port.port()));
    let host_addr = host_socket.local_addr().unwrap();
    d.engine
        .fixture_path(42, Tick::from_nanos(0), Some(host_addr));

    let (control, video, rtsp) = (free_port(), free_port(), free_port());
    let map_port = |protocol, port| Mapping {
        protocol,
        local: port,
        remote: port,
    };
    let (tx, rx) = mpsc::channel::<Request>();
    let worker = thread::Builder::new()
        .stack_size(4 << 20)
        .spawn(move || d.run(rx, |_| Ok(())))
        .unwrap();
    let call = |command| {
        let (reply, result) = mpsc::sync_channel(1);
        tx.send(Request { command, reply }).unwrap();
        result.recv_timeout(Duration::from_secs(5)).unwrap()
    };
    call(Command::Activate(
        target.clone(),
        [
            map_port(Protocol::Udp, control),
            map_port(Protocol::Udp, video),
            map_port(Protocol::Tcp, rtsp),
        ],
    ))
    .unwrap();
    // SAFETY: both pipes are closed once, after their last use below.
    let (input, media) = unsafe { (tsnx_pipe_open(control, 3), tsnx_pipe_open(video, 1)) };
    assert!(!input.is_null() && !media.is_null());

    let stop = Arc::new(AtomicBool::new(false));
    let host = {
        let (stop, frames) = (stop.clone(), frames.clone());
        thread::spawn(move || host(us, host_socket, client, (control, video), &frames, &stop))
    };
    let reader = {
        let (stop, media) = (stop.clone(), media as usize);
        thread::spawn(move || {
            let (mut out, mut buf) = (Vec::new(), [0; 2048]);
            while !stop.load(Ordering::Acquire) {
                // SAFETY: the session closes the pipe after joining this thread.
                let n = unsafe { tsnx_video_read(media as _, buf.as_mut_ptr(), 2048, 50) };
                if n == 1040 {
                    out.push((word(&buf, 1), word(&buf, 0), us()));
                }
            }
            out
        })
    };
    // The host learns the video address from the first ping, as Sunshine does.
    // SAFETY: the pipe is open and both slices outlive the calls.
    assert_eq!(unsafe { tsnx_pipe_send(media, b"PING".as_ptr(), 4) }, 4);
    // Let the WireGuard handshake finish. Its cost is not input latency.
    thread::sleep(Duration::from_millis(200));
    let mut packet = [0; 64];
    let mut call_us = Vec::new();
    for i in 0..inputs {
        packet[..8].copy_from_slice(&(i as u64).to_le_bytes());
        packet[8..16].copy_from_slice(&us().to_le_bytes());
        let before = us();
        // SAFETY: as above.
        assert_eq!(unsafe { tsnx_pipe_send(input, packet.as_ptr(), 64) }, 64);
        call_us.push(us() - before);
        thread::sleep(gap);
    }
    let length = frames.last().map_or(0, |f| (f.0 - frames[0].0) / 90);
    while us() / 1000 < length + 400 {
        thread::sleep(Duration::from_millis(5));
    }
    // The last packet before teardown is ENet's disconnect. It must still go out.
    packet[..8].copy_from_slice(&(inputs as u64).to_le_bytes());
    packet[8..16].copy_from_slice(&us().to_le_bytes());
    // SAFETY: as above, and neither pipe is used after its close.
    unsafe {
        assert_eq!(tsnx_pipe_send(input, packet.as_ptr(), 64), 64);
        tsnx_video_close(input);
    }
    call(Command::Release(target)).unwrap();
    thread::sleep(Duration::from_millis(50));
    stop.store(true, Ordering::Release);
    let (received, video_sent) = host.join().unwrap();
    let packets = reader.join().unwrap();
    // SAFETY: as above.
    unsafe { tsnx_video_close(media) };
    drop(tx);
    worker.join().unwrap();

    let mut ids: Vec<_> = received.iter().map(|r| r.0).collect();
    let reordered = ids.windows(2).filter(|w| w[1] < w[0]).count();
    ids.sort_unstable();
    assert!(
        ids.iter().copied().eq(0..=inputs as u64),
        "lost or repeated control packets: {} of {}",
        ids.len(),
        inputs + 1
    );
    // A frame is ready when its last packet arrives.
    let mut ready: Vec<(u64, u64)> = Vec::new();
    for &(frame, _, at) in &packets {
        match ready.last_mut() {
            Some(last) if last.0 == frame => last.1 = at,
            _ => ready.push((frame, at)),
        }
    }
    Outcome {
        input_us: received
            .iter()
            .filter(|r| r.0 < inputs as u64)
            .map(|r| r.1)
            .collect(),
        call_us,
        reordered,
        video_us: packets.iter().map(|p| p.2 - p.1).collect(),
        video_sent,
        gap_us: ready.windows(2).map(|w| w[1].1 - w[0].1).collect(),
        early: [0, 1].map(|i| early[i].load(Ordering::Relaxed)),
    }
}

fn word(buf: &[u8], i: usize) -> u64 {
    u64::from_le_bytes(buf[i * 8..i * 8 + 8].try_into().unwrap())
}

/// Returns each control packet as (id, one-way time) and the video sent.
fn host(
    us: impl Fn() -> u64,
    socket: UdpSocket,
    client: SocketAddr,
    (control, video): (u16, u16),
    frames: &Frames,
    stop: &AtomicBool,
) -> (Vec<(u64, u64)>, usize) {
    let mut e = super::tests::engine(&Identity::new(&[11; 32], &NODE[1], &DISCO[1]));
    e.fixture_map(&map(1)).unwrap();
    e.fixture_path(42, Tick::from_nanos(0), Some(client));
    let control = e.net().udp_bind(control).unwrap();
    let media = e.net().udp_bind(video).unwrap();
    let send = |e: &mut Engine| {
        while let Some(io) = e.poll_io() {
            if let Io::SendUdp { dst, data } = io {
                let _ = socket.send_to(&data, dst);
            }
        }
    };
    let (mut inputs, mut buf) = (Vec::new(), [0; 4096]);
    let (mut viewer, mut base, mut next, mut sent) = (None, 0, 0, 0);
    while !stop.load(Ordering::Acquire) {
        let now = Tick::from_nanos(us() * 1000);
        e.handle_timeout(now);
        while let Ok((n, src)) = socket.recv_from(&mut buf) {
            let at = us();
            let data = buf[..n].to_vec();
            e.handle_udp(src, &data, now);
            while let Ok((n, _)) = e.net().udp_recv_from(control, &mut buf) {
                assert_eq!(n, 64);
                inputs.push((word(&buf, 0), at - word(&buf, 1)));
            }
            if let Ok((_, src)) = e.net().udp_recv_from(media, &mut buf) {
                viewer.get_or_insert(src);
                base = us();
            }
        }
        if let (Some(viewer), Some(&(ticks, count))) = (viewer, frames.get(next)) {
            if us() >= base + (ticks - frames[0].0) * 100 / 9 {
                for _ in 0..count {
                    let mut data = [0; 1040];
                    data[..8].copy_from_slice(&us().to_le_bytes());
                    data[8..16].copy_from_slice(&(next as u64).to_le_bytes());
                    sent += usize::from(e.net().udp_send_to(media, &data, viewer).is_ok());
                    e.flush(now);
                    send(&mut e);
                }
                next += 1;
            }
        }
        e.flush(now);
        send(&mut e);
        thread::yield_now();
    }
    (inputs, sent)
}

fn steady(count: u64) -> Frames {
    // 60 fps at 20 Mbps with 1024-byte packets.
    (0..count).map(|i| (i * 1500, 41)).collect()
}

fn summary(values: &[u64]) -> String {
    let mut v = values.to_vec();
    v.sort_unstable();
    let Some(max) = v.last() else {
        return "none".into();
    };
    let mean = v.iter().sum::<u64>() as f64 / v.len() as f64;
    format!(
        "mean {mean:.0} p50 {} p99 {} max {max}",
        v[v.len() / 2],
        v[(v.len() * 99).div_ceil(100) - 1]
    )
}

fn report(label: &str, o: &Outcome) {
    println!("{label}");
    println!("  input one-way us: {}", summary(&o.input_us));
    println!("  input caller  us: {}", summary(&o.call_us));
    println!("  video one-way us: {}", summary(&o.video_us));
    println!("  frame gap     us: {}", summary(&o.gap_us));
    println!(
        "  inputs {} reordered {} | video {}/{}",
        o.input_us.len(),
        o.reordered,
        o.video_us.len(),
        o.video_sent
    );
}

// session() checks that every control packet arrives exactly once, including
// one queued immediately before teardown.
#[test]
fn control_survives_video_and_teardown_with_and_without_the_sender() {
    for (immediate, slow) in [(false, false), (true, false), (true, true)] {
        let o = session(immediate, slow, &steady(20), 100, Duration::from_millis(2));
        assert_eq!(o.input_us.len(), 100);
        assert!(o.video_us.len() > o.video_sent / 2);
        // Without these the worker still delivers everything, only later.
        if immediate {
            assert!(o.early[1] > 0, "the sender never sent input");
        } else {
            assert_eq!(o.early, [0, 0]);
        }
        if slow {
            assert!(o.early[0] > 0, "input waited for the whole receive turn");
        }
    }
}

#[test]
#[ignore = "run scripts/replay-tsnx-input.py, optionally with a captured benchmark"]
fn input_latency_replay() {
    let frames = match std::env::var("ARIA_RTP_TRACE") {
        Ok(path) => std::fs::read_to_string(path)
            .unwrap()
            .lines()
            .map(|line| {
                let (ticks, count) = line.split_once(' ').unwrap();
                (ticks.parse().unwrap(), count.parse().unwrap())
            })
            .collect(),
        Err(_) => steady(180),
    };
    let ms = (frames[frames.len() - 1].0 - frames[0].0) / 90;
    let slow = std::env::var_os("ARIA_SLOW_SOCKETS").is_some();
    // Alternate to spread background load over both policies.
    for round in 1..=3 {
        for immediate in [false, true] {
            // An odd interval sweeps every phase of a 60 fps frame.
            let gap = Duration::from_millis(3);
            let o = session(immediate, slow, &frames, (ms / 5) as usize, gap);
            let name = if immediate { "sender" } else { "worker only" };
            report(&format!("round {round}, {name}"), &o);
        }
    }
}
