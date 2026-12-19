use super::*;
use std::thread;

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
    state.update(&packet);
    state.update(&packet);
    let candidates = state.candidates();
    assert_eq!(candidates.len(), 2);
    assert_eq!(candidates[0].display_name, "My.PC 1");
    assert_eq!(candidates[0].target_address, "127.0.0.1:49000");
    assert_eq!(candidates[1].target_address, "[::1]:49000");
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
    state.update(&unrelated);
    let mut goodbye = header(1);
    rr(&mut goodbye, SERVICE, PTR, INSTANCE);
    goodbye[12 + SERVICE.len() + 7] = 0;
    state.update(&goodbye);
    assert!(state.candidates().is_empty());
}

#[test]
fn loopback_browse_follows_ptr_srv_and_address_across_datagrams() {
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
            assert_eq!(&buffer[len - 4..len], &[0, kind as u8, 0, 1]);
            let mut packet = header(1);
            rr(&mut packet, name, kind, &body);
            responder.send_to(&packet, source).unwrap();
        }
    });
    let hosts = browse_on(Ipv4Addr::LOCALHOST, destination, Duration::from_millis(500)).unwrap();
    task.join().unwrap();
    assert_eq!(hosts.len(), 1);
    assert_eq!(hosts[0].target_address, "127.0.0.1");
}
