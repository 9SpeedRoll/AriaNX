use super::*;
use std::io::{Read, Write};
use std::net::Ipv4Addr;

fn link() -> Link {
    Link {
        nonce: 41,
        peer: 77,
        base: 36207,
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
    assert!(Host::new(Link {
        base: 65530,
        ..link()
    })
    .is_err());
}
#[test]
fn loopback_http_and_stream_datagrams_both_directions() {
    let local = Ipv4Addr::LOCALHOST;
    let server = TcpListener::bind((local, 0)).unwrap();
    let game = UdpSocket::bind((local, 0)).unwrap();
    let mut pc = Host::new(link()).unwrap();
    pc.relay.tcp_ports[0] = server.local_addr().unwrap().port();
    pc.relay.udp_ports[0] = game.local_addr().unwrap().port();
    let mut sw = Device::default();
    let mut down = [0; MAX];
    let mut up = [0; MAX];
    let round = |sw: &mut Device, pc: &mut Host, d: &mut [u8], u: &mut [u8]| {
        let n = pc.send(d).unwrap();
        let n = sw.exchange(&d[..n], u).unwrap();
        pc.receive(&u[..n]).unwrap();
    };
    round(&mut sw, &mut pc, &mut down, &mut up);
    let mut client = TcpStream::connect((local, 36207)).unwrap();
    let timeout = Some(Duration::from_secs(1));
    client.set_read_timeout(timeout).unwrap();
    client.write_all(b"GET /serverinfo").unwrap();
    let player = UdpSocket::bind((local, 0)).unwrap();
    player.set_read_timeout(timeout).unwrap();
    game.set_read_timeout(timeout).unwrap();
    player.send_to(b"PING", (local, 36216)).unwrap();
    for _ in 0..5 {
        round(&mut sw, &mut pc, &mut down, &mut up);
    }
    server.set_nonblocking(true).unwrap();
    let (mut host, _) = server.accept().unwrap();
    host.set_read_timeout(timeout).unwrap();
    let mut b = [0; 15];
    host.read_exact(&mut b).unwrap();
    assert_eq!(&b, b"GET /serverinfo");
    let (n, from) = game.recv_from(&mut b).unwrap();
    assert_eq!(&b[..n], b"PING");
    game.send_to(b"video", from).unwrap();
    game.send_to(b"frame2", from).unwrap();
    host.write_all(&[9; 24000]).unwrap();
    for _ in 0..8 {
        round(&mut sw, &mut pc, &mut down, &mut up);
    }
    let mut bytes = [0; 24000];
    client.read_exact(&mut bytes).unwrap();
    assert_eq!(bytes, [9; 24000]);
    for payload in [&b"video"[..], b"frame2"] {
        let (n, from) = player.recv_from(&mut b).unwrap();
        assert_eq!(from.port(), 36216);
        assert_eq!(&b[..n], payload);
    }
    assert!(pc.receive(&up).is_err());
    sw.reset();
    assert!(sw.exchange(&down, &mut up).is_err());
    assert!(TcpListener::bind((local, 36207)).is_ok());
}
