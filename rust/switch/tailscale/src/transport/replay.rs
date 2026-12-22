//! Desktop replay of the production drain loop. The trace supplies the
//! simulated service costs, not the native UDP latency of a Switch.
use super::*;

// Only replace the native syscall. Use the same slot parser, batch boundaries,
// short reads and fallback logic as a Switch. Actual IPC delays are unknown.
fn desktop_batch(socket: &UdpSocket, buf: &mut [u8]) -> i32 {
    let mut count = 0;
    for slot in buf.as_chunks_mut::<2048>().0.iter_mut().take(VIDEO_BATCH) {
        match socket.recv_from(&mut slot[8..]) {
            Ok((len, SocketAddr::V4(src))) => {
                slot[..4].copy_from_slice(&src.ip().octets());
                slot[4..6].copy_from_slice(&src.port().to_be_bytes());
                slot[6..8].copy_from_slice(&(len as u16).to_ne_bytes());
                count += 1;
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
            other => panic!("unexpected replay datagram: {other:?}"),
        }
    }
    count
}

#[test]
fn release_boundaries_match_on_short_batches_and_fallback() {
    for fallback in [false, true] {
        let sender = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = socket.local_addr().unwrap();
        socket.set_nonblocking(true).unwrap();
        let mut net = Network::new().unwrap();
        net.udp = Some(socket);
        net.test_batch = Some(if fallback { |_, _| -1 } else { desktop_batch });
        for n in [1, 15, 16, 17, 31, 32, 33, 47, 48, 0] {
            for i in 0..n {
                sender.send_to(&[i as u8], addr).unwrap();
            }
            let mut packets = 0;
            let mut releases = Vec::new();
            let full = net.drain_udp(true, |event| match event {
                Receive::Packet(src, data) => {
                    assert_eq!(src, sender.local_addr().unwrap());
                    assert_eq!(data, [packets as u8]);
                    packets += 1;
                }
                Receive::VideoReady => releases.push(packets),
            });
            let expected: Vec<_> = (0..n).step_by(16).map(|i| (i + 16).min(n)).collect();
            assert_eq!(releases, expected);
            assert_eq!(packets, n);
            assert_eq!(full, n == 48);
        }
        assert_eq!(net.batch_disabled, fallback);
        assert_eq!(
            net.batched_packets,
            if fallback { 0 } else { net.outer_packets }
        );
    }
}

fn report(label: &str, stamps: &[Duration]) {
    let mut gaps: Vec<f64> = stamps
        .windows(2)
        .map(|w| (w[1] - w[0]).as_secs_f64() * 1000.)
        .collect();
    gaps.sort_by(f64::total_cmp);
    println!(
        "{label} frames={} mean_ms={:.2} p99_ms={:.2} under5ms={} over33ms={} mean_abs_error_ms={:.2}",
        stamps.len(),
        gaps.iter().sum::<f64>() / gaps.len() as f64,
        gaps[(gaps.len() * 99).div_ceil(100) - 1],
        gaps.iter().filter(|&&v| v < 5.).count(),
        gaps.iter().filter(|&&v| v > 100. / 3.).count(),
        gaps.iter().map(|x| (x - 1000. / 60.).abs()).sum::<f64>() / gaps.len() as f64,
    );
}

#[test]
#[ignore = "run scripts/replay-tsnx-scheduler.py --native with a captured benchmark"]
fn direct_schedule_replay() {
    let input = std::fs::read_to_string(std::env::var("ARIA_DIRECT_TRACE").unwrap()).unwrap();
    let sender = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let addr = socket.local_addr().unwrap();
    socket.set_nonblocking(true).unwrap();
    let mut net = Network::new().unwrap();
    net.udp = Some(socket);
    net.test_batch = Some(desktop_batch);
    let mut before = Vec::new();
    let mut after = Vec::new();
    let clock = Instant::now();
    let mut start = Duration::ZERO;
    for row in input.lines() {
        let mut values = row.split_whitespace().map(|v| v.parse::<u64>().unwrap());
        let batch = Duration::from_micros(values.next().unwrap());
        let turn = Duration::from_micros(values.next().unwrap());
        let mask = values.next().unwrap();
        for i in 0..DIRECT_LIMIT {
            sender.send_to(&[i as u8; 1040], addr).unwrap();
        }
        let mut n = 0;
        let mut pending = 0;
        let full = net.drain_udp(true, |event| match event {
            Receive::Packet(_, bytes) => {
                assert_eq!(bytes.len(), 1040);
                assert_eq!(bytes[0], n as u8);
                pending += (mask >> n) & 1;
                n += 1;
            }
            Receive::VideoReady => {
                let deadline = start + batch * (n / VIDEO_BATCH) as u32;
                std::thread::sleep(deadline.saturating_sub(clock.elapsed()));
                let now = clock.elapsed();
                after.extend(std::iter::repeat_n(now, pending as usize));
                pending = 0;
            }
        });
        assert!(full);
        assert_eq!((n, pending), (DIRECT_LIMIT, 0));
        // Same clock, same datagrams. The old release point was after the
        // last receive, before accounting for any loopback listener work.
        before.extend(std::iter::repeat_n(
            clock.elapsed(),
            mask.count_ones() as usize,
        ));
        assert_eq!(before.len(), after.len());
        start += turn;
        std::thread::sleep(start.saturating_sub(clock.elapsed()));
    }
    assert_eq!(net.outer_full as usize, input.lines().count());
    assert_eq!(net.batch_calls as usize, 3 * input.lines().count());
    assert_eq!(net.batched_packets, net.outer_packets);
    assert!(after.iter().zip(&before).all(|(a, b)| a <= b));
    report("end of turn", &before);
    report("per batch", &after);
}
