use super::*;
use rtsp::{tsnx_rtsp_close, tsnx_rtsp_read, tsnx_rtsp_start};
use video::{tsnx_pipe_open, tsnx_pipe_send, tsnx_pipe_wait, tsnx_video_close, tsnx_video_read};

// Run the same peer against the previous loopback transport, Test 17's
// receive-only video inbox, and the new bidirectional endpoint.
fn conversation(kind: u8, native: bool, video_inbox: bool) -> Vec<Vec<u8>> {
    let (mut a, mut b) = (stack(2), stack(3));
    crate::udp::configure(&mut a);
    let mut relay = Relay::new(Ipv4Addr::new(127, 0, 0, 3));
    let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let dest = socket.local_addr().unwrap();
    let port = dest.port();
    socket.set_nonblocking(true).unwrap();
    relay.listeners.push((
        Mapping {
            protocol: Protocol::Udp,
            local: port,
            remote: port,
        },
        Listener::Udp {
            video: video::Port::register(port),
            socket,
            overlay: a.udp_bind(0).unwrap(),
            client: None,
        },
    ));
    let host = b.udp_bind(port).unwrap();
    let local = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    local
        .set_read_timeout(Some(Duration::from_secs(1)))
        .unwrap();
    let q = if native {
        tsnx_pipe_open(port, kind)
    } else if video_inbox {
        video::tsnx_video_open(port, local.local_addr().unwrap().port())
    } else {
        std::ptr::null()
    };
    assert_eq!(!q.is_null(), native || video_inbox);
    let mut result = Vec::new();
    let mut buf = [0; 2048];
    let mut tick = 0;
    for round in 0..3 {
        for seq in 0..8 {
            let msg = [kind, round, seq, 0, 255];
            if native {
                assert_eq!(unsafe { tsnx_pipe_send(q, msg.as_ptr(), msg.len()) }, 5);
            } else {
                assert_eq!(local.send_to(&msg, dest).unwrap(), 5);
            }
        }
        tick += 1;
        assert_eq!(relay.pump(&mut a), native);
        exchange(&mut a, &mut b, tick);
        for seq in 0..8 {
            let (n, src) = b.udp_recv_from(host, &mut buf).unwrap();
            assert_eq!(&buf[..n], &[kind, round, seq, 0, 255]);
            result.push(buf[..n].to_vec());
            let mut reply = vec![seq; [1, 32, 64, 128, 256, 512, 1024, 1040][seq as usize]];
            reply[0] = round;
            b.udp_send_to(host, &reply, src).unwrap();
        }
        tick += 1;
        exchange(&mut a, &mut b, tick);
        assert!(!relay.pump(&mut a));
        for _ in 0..8 {
            let n = if q.is_null() {
                local.recv(&mut buf).unwrap()
            } else {
                let n = unsafe { tsnx_video_read(q, buf.as_mut_ptr(), 2048, 100) };
                assert!(n > 0);
                n as usize
            };
            result.push(buf[..n].to_vec());
        }
    }
    assert_eq!(relay.stats.counters.forwarded, 24);
    assert_eq!(relay.stats.counters.forward_errors, 0);
    if !q.is_null() {
        unsafe {
            tsnx_video_close(q);
        }
    }
    relay.stop(&mut a);
    assert!(tsnx_pipe_open(port, kind).is_null());
    result
}

#[test]
fn same_bytes_and_order_as_previous_tailscale_client() {
    for kind in 1..=3 {
        let previous = conversation(kind, false, kind == 1);
        assert_eq!(conversation(kind, true, false), previous);
    }
}

#[test]
fn rtsp_partial_reads_eof_and_cancel() {
    assert_eq!(rtsp_replies(true), rtsp_replies(false));
}

fn rtsp_replies(native: bool) -> Vec<Vec<u8>> {
    let mut replies = Vec::new();
    let (mut a, mut b) = (stack(2), stack(3));
    let mut relay = Relay::new(Ipv4Addr::new(127, 0, 0, 3));
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    listener.set_nonblocking(true).unwrap();
    relay.listeners.push((
        Mapping {
            protocol: Protocol::Tcp,
            local: port,
            remote: port,
        },
        Listener::Tcp(listener, rtsp::Port::register(port)),
    ));
    let server = b.tcp_listen(port, 4).unwrap();
    let mut tick = 0;
    let mut bytes = [0; 37];
    // SAFETY: the client is single-threaded and all handles are closed once.
    unsafe {
        for value in 1..=5 {
            let mut local = None;
            let client = if native {
                let q = tsnx_rtsp_start(port, [value; 32].as_ptr(), 32);
                assert!(!q.is_null());
                assert_eq!(tsnx_rtsp_read(q, bytes.as_mut_ptr(), 37, 0), -2);
                q
            } else {
                let mut socket = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(1)))
                    .unwrap();
                socket.write_all(&[value; 32]).unwrap();
                local = Some(socket);
                std::ptr::null_mut()
            };
            let mut peer = None;
            let mut sent = false;
            for _ in 0..100 {
                tick += 1;
                relay.pump(&mut a);
                exchange(&mut a, &mut b, tick);
                if peer.is_none() {
                    peer = b.tcp_accept(server).ok().map(|p| p.0);
                }
                if let Some(id) = peer {
                    if !sent && b.recv(id, &mut bytes) == Ok(32) {
                        assert_eq!(bytes[..32], [value; 32]);
                        assert_eq!(b.send(id, &[value; 2048]), Ok(2048));
                        b.shutdown_write(id).unwrap();
                        sent = true;
                    }
                }
            }
            let mut response = vec![];
            loop {
                let n = match local.as_mut() {
                    Some(s) => s.read(&mut bytes).unwrap() as i32,
                    None => tsnx_rtsp_read(client, bytes.as_mut_ptr(), 37, 0),
                };
                assert!(n >= 0, "read returned {n}");
                if n == 0 {
                    break;
                }
                response.extend_from_slice(&bytes[..n as usize]);
            }
            assert_eq!(response, vec![value; 2048]);
            replies.push(response);
            tsnx_rtsp_close(client);
            b.close(peer.unwrap());
        }
        let client = tsnx_rtsp_start(port, b"x".as_ptr(), 1);
        assert!(!client.is_null());
        relay.pump(&mut a);
        relay.stop(&mut a);
        assert_eq!(tsnx_rtsp_read(client, bytes.as_mut_ptr(), 37, 100), -1);
        tsnx_rtsp_close(client);
        assert!(tsnx_rtsp_start(port, b"x".as_ptr(), 1).is_null());
    }
    replies
}

#[test]
fn saturated_control_preserves_order_and_recovers() {
    let mut a = stack(2);
    let mut b = stack(3);
    let port = video::Port::register(3226);
    let q = tsnx_pipe_open(3226, 3);
    assert!(!q.is_null());
    let socket = a.udp_bind(0).unwrap();
    let peer = b.udp_bind(3226).unwrap();
    let mut buf = [0; 4096];
    let mut stats = crate::udp::Stats::default();
    let mut tick = 0;
    unsafe {
        for _ in 0..2 {
            for id in 0u8..64 {
                assert_eq!(tsnx_pipe_send(q, [id].as_ptr(), 1), 1);
            }
            assert_eq!(tsnx_pipe_send(q, b"x".as_ptr(), 1), 0);
            port.native().unwrap().upstream(
                &mut a,
                socket,
                ([127, 0, 0, 3], 3226).into(),
                &mut buf,
                &mut stats,
            );
            tick += 1;
            exchange(&mut a, &mut b, tick);
            for id in 0u8..64 {
                assert_eq!(b.udp_recv_from(peer, &mut buf).unwrap().0, 1);
                assert_eq!(buf[0], id);
            }
        }
        tsnx_video_close(q);
    }
}

#[test]
fn grouped_poll_preserves_non_native_indices() {
    assert_eq!(expand_mask(0b101, 0b01010, 5), 0b10001);
    assert_eq!(expand_mask(1, 0x7fff_ffff, 32), 1 << 31);
    assert_eq!(expand_mask(0, u32::MAX, 32), 0);
}

#[test]
fn native_datagrams_round_trip_and_close() {
    let (mut a, mut b) = (stack(2), stack(3));
    let mut relay = Relay::new(Ipv4Addr::new(127, 0, 0, 3));
    let mut clients = Vec::new();
    for kind in 1..=3 {
        let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = socket.local_addr().unwrap().port();
        socket.set_nonblocking(true).unwrap();
        let overlay = a.udp_bind(0).unwrap();
        let peer = b.udp_bind(port).unwrap();
        assert!(tsnx_pipe_open(port, kind).is_null());
        relay.listeners.push((
            Mapping {
                protocol: Protocol::Udp,
                local: port,
                remote: port,
            },
            Listener::Udp {
                video: video::Port::register(port),
                socket,
                overlay,
                client: None,
            },
        ));
        let q = tsnx_pipe_open(port, kind);
        assert!(!q.is_null());
        assert!(tsnx_pipe_open(port, kind).is_null());
        // SAFETY: this test is the sole owner through tsnx_video_close.
        unsafe {
            assert_eq!(tsnx_pipe_wait(q, 0), 0);
            assert_eq!(tsnx_pipe_send(q, [kind; 12].as_ptr(), 12), 12);
        }
        clients.push((kind, q, peer));
    }
    relay.pump(&mut a);
    exchange(&mut a, &mut b, 1);
    let mut buf = [0; 4096];
    for &(kind, _, peer) in &clients {
        let (n, addr) = b.udp_recv_from(peer, &mut buf).unwrap();
        assert_eq!(buf[..n], [kind; 12]);
        let other = b.udp_bind(0).unwrap();
        b.udp_send_to(other, b"wrong", addr).unwrap();
        b.udp_send_to(peer, &[kind; 1024], addr).unwrap();
    }
    exchange(&mut a, &mut b, 2);
    relay.deliver_datagrams(&mut a);
    for &(kind, q, _) in &clients {
        unsafe {
            assert_eq!(tsnx_pipe_wait(q, 0), 1);
            assert_eq!(tsnx_video_read(q, buf.as_mut_ptr(), 4096, 0), 1024);
            assert_eq!(buf[..1024], [kind; 1024]);
            assert_eq!(tsnx_video_read(q, buf.as_mut_ptr(), 4096, 0), 0);
        }
    }
    assert_eq!(relay.stats.counters.unexpected_source, 3);
    assert_eq!(relay.stats.counters.video_queued, 1);
    assert_eq!(relay.stats.counters.send_batches, 0);
    relay.stop(&mut a);
    for (_, q, _) in clients {
        unsafe {
            assert_eq!(tsnx_pipe_wait(q, 100), -1);
            assert_eq!(tsnx_pipe_send(q, b"x".as_ptr(), 1), -1);
            tsnx_video_close(q);
        }
    }
}

mod lifecycle;
