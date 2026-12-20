use super::*;
use std::net::Ipv6Addr;
use std::thread;

const AAAA: u16 = 28;
const INSTANCE: &[u8] = b"\x07My.PC 1\x09_nvstream\x04_tcp\x05local\0";
const HOST: &[u8] = b"\x02pc\x05local\0";

fn header(count: u8) -> Vec<u8> {
    vec![0, 0, 0x84, 0, 0, 0, 0, count, 0, 0, 0, 0]
}

fn rr(packet: &mut Vec<u8>, name: &[u8], kind: u16, body: &[u8]) {
    packet.extend_from_slice(name);
    packet.extend_from_slice(&kind.to_be_bytes());
    packet.extend_from_slice(&[0x80, 1, 0, 0, 0, 120]);
    packet.extend_from_slice(&(body.len() as u16).to_be_bytes());
    packet.extend_from_slice(body);
}

fn answer(name: &[u8], kind: u16, body: &[u8], ttl: u32) -> Vec<u8> {
    let mut packet = header(1);
    rr(&mut packet, name, kind, body);
    let start = 12 + name.len() + 4;
    packet[start..start + 4].copy_from_slice(&ttl.to_be_bytes());
    packet
}

fn service(port: u16) -> Vec<u8> {
    let mut body = vec![0; 4];
    body.extend_from_slice(&port.to_be_bytes());
    body.extend_from_slice(HOST);
    body
}

fn compressed_response() -> Vec<u8> {
    let mut packet = query(SERVICE, PTR);
    packet[2] = 0x84;
    packet[7] = 1;
    packet[11] = 4;
    let instance_offset = packet.len() as u8 + 12;
    rr(&mut packet, &[0xc0, 12], PTR, b"\x07My.PC 1\xc0\x0c");
    rr(&mut packet, &[0xc0, instance_offset], SRV, &service(49000));
    rr(&mut packet, b"\x02PC\x05LOCAL\0", A, &[127, 0, 0, 1]);
    rr(&mut packet, HOST, AAAA, &Ipv6Addr::LOCALHOST.octets());
    rr(&mut packet, b"\x05other\x05local\0", A, &[127, 0, 0, 2]);
    packet
}

#[test]
fn compressed_additional_records_and_case_insensitive_targets() {
    let mut state = Browse::default();
    let packet = compressed_response();
    state.update(Ipv4Addr::LOCALHOST, &packet, Duration::ZERO);
    state.update(Ipv4Addr::LOCALHOST, &packet, Duration::ZERO);
    let candidates = state.candidates(Duration::ZERO);
    assert_eq!(candidates.len(), 1);
    assert_eq!(candidates[0].display_name, "My.PC 1");
    assert_eq!(candidates[0].target_address, "127.0.0.1:49000");
    assert!(candidates[0].is_direct());
}

#[test]
fn ignore_truncated_cyclic_unrelated_and_goodbye_answers() {
    let packet = compressed_response();
    for len in 0..packet.len() {
        assert!(records(&packet[..len]).is_none());
    }
    let mut cycle = header(1);
    rr(&mut cycle, &[0xc0, 12], A, &[127, 0, 0, 1]);
    assert!(records(&cycle).is_none());

    let mut unrelated = header(3);
    rr(
        &mut unrelated,
        b"\x04_ssh\x04_tcp\x05local\0",
        PTR,
        INSTANCE,
    );
    rr(&mut unrelated, INSTANCE, SRV, &service(DEFAULT_PORT));
    rr(&mut unrelated, HOST, A, &[127, 0, 0, 1]);
    let mut state = Browse::default();
    state.update(Ipv4Addr::LOCALHOST, &unrelated, Duration::ZERO);
    let goodbye = answer(SERVICE, PTR, INSTANCE, 0);
    state.update(Ipv4Addr::LOCALHOST, &goodbye, Duration::ZERO);
    assert!(state.candidates(Duration::ZERO).is_empty());
}

#[test]
fn multicast_requires_an_on_link_unicast_responder() {
    let local = Ipv4Addr::new(192, 168, 1, 130);
    let mask = Ipv4Addr::new(255, 255, 255, 192);
    let destination = SocketAddr::from(([224, 0, 0, 251], 5353));
    let allowed =
        |ip, port| eligible_source(local, mask, destination, SocketAddr::from((ip, port)));
    assert_eq!(
        allowed([192, 168, 1, 131], 5353),
        Some([192, 168, 1, 131].into())
    );
    assert_eq!(allowed([192, 168, 1, 131], 9999), None);
    for ip in [
        [127, 0, 0, 1],
        [192, 168, 1, 130],
        [192, 168, 1, 128],
        [192, 168, 1, 191],
        [192, 168, 1, 192],
        [192, 168, 1, 127],
        [203, 0, 113, 10],
        [0; 4],
        [255; 4],
        [224, 0, 0, 251],
    ] {
        assert_eq!(allowed(ip, 5353), None);
    }
}

#[test]
fn verification_cannot_be_redirected_or_spliced_across_responders() {
    let source = Ipv4Addr::new(192, 168, 1, 131);
    let other = Ipv4Addr::new(192, 168, 1, 132);
    let mut packet = header(6);
    rr(&mut packet, SERVICE, PTR, INSTANCE);
    rr(&mut packet, INSTANCE, SRV, &service(49000));
    for ip in [Ipv4Addr::LOCALHOST, other, Ipv4Addr::new(203, 0, 113, 1)] {
        rr(&mut packet, HOST, A, &ip.octets());
    }
    rr(&mut packet, HOST, AAAA, &Ipv6Addr::LOCALHOST.octets());
    let mut state = Browse::default();
    state.update(source, &packet, Duration::ZERO);
    let mut address = header(1);
    rr(&mut address, HOST, A, &other.octets());
    state.update(other, &address, Duration::ZERO);
    crate::resolve_hosts(state.candidates(Duration::ZERO), |_| {
        panic!("unrelated endpoint reached verification")
    });

    let mut state = Browse::default();
    state.update(source, &packet, Duration::ZERO);
    let mut correct = header(1);
    rr(&mut correct, HOST, A, &source.octets());
    state.update(source, &correct, Duration::ZERO);
    let mut probes = Vec::new();
    crate::resolve_hosts(state.candidates(Duration::ZERO), |candidate| {
        probes.push(candidate.target_address.clone());
        None
    });
    assert_eq!(probes, ["192.168.1.131:49000"]);
}

#[test]
fn loopback_browse_requests_unicast_for_ptr_and_split_srv_and_a() {
    let responder = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    responder
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let destination = responder.local_addr().unwrap();
    let task = thread::spawn(move || {
        let mut buffer = [0; 512];
        for (name, kind, body) in [
            (SERVICE, PTR, INSTANCE.to_vec()),
            (INSTANCE, SRV, service(DEFAULT_PORT)),
            (HOST, A, vec![127, 0, 0, 1]),
        ] {
            let (len, source) = responder.recv_from(&mut buffer).unwrap();
            assert!(source.ip().is_loopback());
            assert_eq!(&buffer[..12], &[0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0]);
            assert!(buffer[12..len - 4].eq_ignore_ascii_case(name));
            // A responder honoring QU only sends to the ephemeral source
            // port for an explicit unicast question, including follow-ups.
            assert_eq!(&buffer[len - 4..len], &[0, kind as u8, 0x80, 1]);
            let mut packet = header(if kind == SRV { 3 } else { 1 });
            rr(&mut packet, name, kind, &body);
            if kind == SRV {
                rr(
                    &mut packet,
                    HOST,
                    AAAA,
                    &Ipv6Addr::from(0xfe80_u128 << 112 | 1).octets(),
                );
                rr(&mut packet, HOST, AAAA, &Ipv6Addr::LOCALHOST.octets());
            }
            responder.send_to(&packet, source).unwrap();
        }
    });
    let hosts = browse_on(
        Ipv4Addr::LOCALHOST,
        Ipv4Addr::new(255, 0, 0, 0),
        destination,
        Duration::from_millis(500),
    )
    .unwrap();
    task.join().unwrap();
    assert_eq!(hosts.len(), 1);
    assert_eq!(hosts[0].target_address, "127.0.0.1");
}

#[test]
fn every_link_expires_unless_the_responder_renews_it() {
    let ip = Ipv4Addr::LOCALHOST;
    for (name, kind, body) in [
        (SERVICE, PTR, INSTANCE.to_vec()),
        (INSTANCE, SRV, service(49000)),
        (HOST, A, ip.octets().to_vec()),
    ] {
        let browse = |ttl| {
            let mut state = Browse::default();
            state.update(ip, &compressed_response(), Duration::ZERO);
            state.update(ip, &answer(name, kind, &body, ttl), Duration::ZERO);
            state
        };
        assert!(browse(0).candidates(Duration::ZERO).is_empty());
        assert!(browse(1).candidates(Duration::from_secs(1)).is_empty());
        let mut state = browse(1);
        state.update(
            ip,
            &answer(name, kind, &body, 1),
            Duration::from_millis(500),
        );
        let active = state.candidates(Duration::from_secs(1));
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].target_address, "127.0.0.1:49000");
    }
}

#[test]
fn changed_port_survives_an_old_goodbye_and_a_different_responders_withdrawal() {
    let ip = Ipv4Addr::LOCALHOST;
    let other = Ipv4Addr::new(127, 0, 0, 2);
    let mut state = Browse::default();
    state.update(ip, &compressed_response(), Duration::ZERO);
    state.update(
        ip,
        &answer(INSTANCE, SRV, &service(49001), 10),
        Duration::ZERO,
    );
    state.update(
        ip,
        &answer(INSTANCE, SRV, &service(49000), 0),
        Duration::ZERO,
    );
    state.update(other, &answer(SERVICE, PTR, INSTANCE, 0), Duration::ZERO);
    let active = state.candidates(Duration::ZERO);
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].target_address, "127.0.0.1:49001");
}

#[test]
fn flushed_address_sets_cannot_redirect_or_leave_the_previous_ip_active() {
    let ip = Ipv4Addr::LOCALHOST;
    let other = [127, 0, 0, 2];
    let browse = |packet: &[u8]| {
        let mut state = Browse::default();
        state.update(ip, &compressed_response(), Duration::ZERO);
        state.update(ip, packet, Duration::ZERO);
        state.candidates(Duration::ZERO)
    };
    let mut changed = answer(HOST, A, &other, 120);
    assert!(browse(&changed).is_empty());
    changed[12 + HOST.len() + 2] = 0; // Additional address without cache flush.
    assert_eq!(browse(&changed).len(), 1);
    for ips in [[ip.octets(), other], [other, ip.octets()]] {
        let mut packet = header(2);
        for address in ips {
            rr(&mut packet, HOST, A, &address);
        }
        assert_eq!(browse(&packet)[0].target_address, "127.0.0.1:49000");
    }
    let mut malformed = answer(HOST, A, &other, 120);
    malformed[7] = 2; // No second record. Discard the entire datagram.
    assert_eq!(browse(&malformed).len(), 1);
    let mut unavailable = vec![0; 6];
    unavailable.push(0); // Root target: service unavailable.
    assert!(browse(&answer(INSTANCE, SRV, &unavailable, 120)).is_empty());
}

#[test]
fn loopback_retries_one_lost_question_before_the_original_deadline() {
    let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let destination = socket.local_addr().unwrap();
    let task = thread::spawn(move || {
        let mut packet = [0; 512];
        let (_, first) = socket.recv_from(&mut packet).unwrap();
        let (n, second) = socket.recv_from(&mut packet).unwrap();
        assert_eq!(first, second);
        assert_eq!(&packet[..n], query(SERVICE, PTR));
        socket.send_to(&compressed_response(), second).unwrap();
    });
    let found = browse_on(
        Ipv4Addr::LOCALHOST,
        Ipv4Addr::new(255, 0, 0, 0),
        destination,
        Duration::from_secs(2),
    )
    .unwrap();
    task.join().unwrap();
    assert_eq!(found[0].target_address, "127.0.0.1:49000");
}

#[test]
fn silent_responder_allows_cancellation_between_reads() {
    let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let checked = std::cell::Cell::new(false);
    let err = browse_until(
        Ipv4Addr::LOCALHOST,
        Ipv4Addr::new(255, 0, 0, 0),
        socket.local_addr().unwrap(),
        Duration::from_secs(3),
        || checked.replace(true),
    )
    .unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::Interrupted);
}

#[test]
fn loopback_withdrawn_instance_is_not_probed_at_end_of_browse() {
    let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let destination = socket.local_addr().unwrap();
    let task = thread::spawn(move || {
        let (_, peer) = socket.recv_from(&mut [0u8; 512]).unwrap();
        socket.send_to(&compressed_response(), peer).unwrap();
        let goodbye = answer(SERVICE, PTR, &INSTANCE.to_ascii_uppercase(), 0);
        socket.send_to(&goodbye, peer).unwrap();
    });
    let candidates = browse_on(
        Ipv4Addr::LOCALHOST,
        Ipv4Addr::new(255, 0, 0, 0),
        destination,
        Duration::from_millis(500),
    )
    .unwrap();
    task.join().unwrap();
    crate::resolve_hosts(candidates, |_| {
        panic!("withdrawn host reached the verifier")
    });
}
