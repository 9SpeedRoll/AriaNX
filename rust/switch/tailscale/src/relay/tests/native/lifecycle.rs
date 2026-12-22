use super::*;

#[test]
fn disconnect_survives_close_until_pump_or_release() {
    for immediate in [false, true] {
        let (mut a, mut b) = (stack(2), stack(3));
        let mut relay = Relay::new(Ipv4Addr::new(127, 0, 0, 3));
        let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        socket.set_nonblocking(true).unwrap();
        let port = socket.local_addr().unwrap().port();
        let peer = b.udp_bind(port).unwrap();
        let mapping = Mapping {
            protocol: Protocol::Udp,
            local: port,
            remote: port,
        };
        relay.listeners.push((
            mapping,
            Listener::Udp {
                video: video::Port::register(port),
                socket,
                overlay: a.udp_bind(0).unwrap(),
                client: None,
            },
        ));
        let q = tsnx_pipe_open(port, 3);
        assert!(!q.is_null());
        unsafe {
            assert_eq!(tsnx_pipe_send(q, b"bye".as_ptr(), 3), 3);
            tsnx_video_close(q);
        }
        if immediate {
            relay.stop(&mut a);
            assert!(tsnx_pipe_open(port, 3).is_null());
        } else {
            assert!(relay.pump(&mut a));
            assert!(!relay.pump(&mut a));
        }
        exchange(&mut a, &mut b, 1);
        let mut buf = [0; 8];
        assert_eq!(b.udp_recv_from(peer, &mut buf).unwrap().0, 3);
        assert_eq!(&buf[..3], b"bye");
        let _fresh = immediate.then(|| video::Port::register(port));
        let q = tsnx_pipe_open(port, 3);
        assert!(!q.is_null());
        unsafe {
            assert_eq!(tsnx_pipe_wait(q, 0), 0);
            tsnx_video_close(q);
        }
        relay.pump(&mut a);
        exchange(&mut a, &mut b, 2);
        assert!(b.udp_recv_from(peer, &mut buf).is_err());
    }
}

fn transaction(port: u16, cancel: bool, exhaust: bool, reset: bool) {
    let (mut a, mut b) = (stack(2), stack(3));
    let mut endpoint = rtsp::Port::register(port);
    let remote = ([127, 0, 0, 3], port).into();
    let now = std::time::Instant::now();
    let mut buf = [0; 128];
    let client = unsafe { tsnx_rtsp_start(port, b"PLAY".as_ptr(), 4) };
    assert!(!client.is_null());
    let mut listener = None;
    let mut peer = None;
    let mut seen = Vec::new();
    let mut responses = Vec::new();
    for tick in 0..=1100 {
        if tick == 15 {
            if cancel {
                unsafe { tsnx_rtsp_close(client) };
            }
            if !exhaust {
                listener = Some(b.tcp_listen(port, 4).unwrap());
            }
        }
        let ms = tick * 10;
        endpoint.pump_with_clock(&mut a, remote, &mut buf, || now + Duration::from_millis(ms));
        exchange(&mut a, &mut b, ms);
        if let Some(server) = listener {
            if let Ok((id, _)) = b.tcp_accept(server) {
                assert!(!cancel && peer.is_none() && (500..1000).contains(&ms));
                peer = Some(id);
            }
        }
        if let Some(id) = peer {
            if let Ok(n) = b.recv(id, &mut buf) {
                if n > 0 {
                    seen.extend_from_slice(&buf[..n]);
                    if reset {
                        b.abort(id);
                    } else {
                        b.send(id, b"OK").unwrap();
                        b.shutdown_write(id).unwrap();
                    }
                }
            }
        }
        if !cancel {
            let n = unsafe { tsnx_rtsp_read(client, buf.as_mut_ptr(), buf.len(), 0) };
            if exhaust && ms < 10000 {
                assert_eq!(n, -2);
            }
            if n != -2 {
                responses.push(n);
            }
        }
    }
    if cancel {
        assert!(seen.is_empty());
        return;
    }
    unsafe {
        tsnx_rtsp_close(client);
    }
    if exhaust {
        assert!(seen.is_empty());
        assert_eq!(responses.first(), Some(&-1));
    } else {
        assert_eq!(seen, b"PLAY");
        if !reset {
            assert_eq!(&responses[..2], &[2, 0]);
        }
    }
}

#[test]
fn delayed_listener_accepts_one_request() {
    transaction(3271, false, false, false);
}
#[test]
fn cancel_during_retry_delay() {
    transaction(3272, true, false, false);
}
#[test]
fn refusal_exhausts_deadline() {
    transaction(3273, false, true, false);
}
#[test]
fn reset_after_transmission_never_replays() {
    transaction(3274, false, false, true);
}
