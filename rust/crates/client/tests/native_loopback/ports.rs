//! Exercise the connection owner and lease in synchronous renderer callbacks.
//! test-switch-rtsp additionally exercises the native RTSP callback itself.
use super::Protocol;
use artemis_client::control::Endpoint;
use artemis_remote::{
    ports::{Mapping, Protocol::Udp, LOOPBACK},
    Manager, Peer, Provider, ProviderId, Routes, StreamPorts, Target, TunnelStatus,
};

pub const UDP: [u16; 3] = [48000, 47998, 47999];

pub fn check_binding() -> bool {
    assert!(StreamPorts::resolve("192.0.2.1", 47998, 53001).is_err());
    let listener = StreamPorts::resolve(LOOPBACK, 47998, 53001);
    if let Err(artemis_remote::RouteError::Refused(reason)) = &listener {
        // NetBird's fixed listeners must retain their negotiated destinations.
        assert_eq!(reason, "NetBird SETUP already complete");
        return true;
    }
    assert_eq!(listener, Ok(53001));
    // All sessions dial localhost. Only a tunnel must see the provider
    // refusal, so binding either session by address alone fails the test.
    StreamPorts::resolve(LOOPBACK, 47998, 53002).is_err()
}

pub fn endpoint(
    protocol: Protocol,
    host: &super::Host,
    _rtsp_port: u16,
    advertised: [u16; 3],
    refuse: Option<u16>,
) -> (Endpoint, Option<Manager>) {
    let direct = &host.endpoint;
    if protocol == Protocol::EncryptedControl {
        return (direct.clone(), None);
    }
    #[cfg(feature = "test-switch-rtsp")]
    let netbird = host.fixed.is_some();
    #[cfg(not(feature = "test-switch-rtsp"))]
    let netbird = false;
    let local = if netbird { UDP } else { advertised };
    let tunnel = Tunnel {
        netbird,
        setup: if cfg!(feature = "test-switch-rtsp") {
            local.into_iter().zip(advertised).collect()
        } else {
            Default::default()
        },
        refuse,
        prepared: false,
        peer: Peer {
            id: "fixture".into(),
            addresses: vec!["192.0.2.1".parse().unwrap()],
            online: true,
            ..Default::default()
        },
    };
    let id = tunnel.id();
    let manager = Manager::new(vec![Box::new(tunnel)]).unwrap();
    assert_eq!(manager.select(id, |_| {}), TunnelStatus::Running);
    let lease = manager.acquire_peer(id, "fixture", "192.0.2.1").unwrap();
    #[cfg(feature = "test-switch-rtsp")]
    if netbird {
        let endpoint = super::netbird::endpoint(host, _rtsp_port, lease);
        return (endpoint, Some(manager));
    }
    let mut endpoint = Endpoint::from_lease(lease).unwrap();
    // Use the fixture's HTTP port. TLS and RTSP ports come from
    // discovery and launch. The leased peer identity stays on the tunnel.
    endpoint.address = format!("192.0.2.1:{}", direct.address.http_port())
        .parse()
        .unwrap();
    (endpoint, Some(manager))
}

struct Tunnel {
    netbird: bool,
    setup: std::collections::VecDeque<(u16, u16)>,
    refuse: Option<u16>,
    prepared: bool,
    peer: Peer,
}

impl Provider for Tunnel {
    fn id(&self) -> ProviderId {
        if self.netbird {
            ProviderId::NetBird
        } else if cfg!(feature = "switch-tailscale") {
            ProviderId::Tailscale
        } else {
            ProviderId::WireGuard
        }
    }
    fn available(&self) -> bool {
        true
    }
    fn start(&mut self) -> Result<(), String> {
        Ok(())
    }
    fn stop(&mut self) {}
    fn exit_routes(&self) -> Option<Routes<'_>> {
        // The fixture owns an immutable table with no SDK or pump.
        Some(self.routes())
    }
    fn routes(&self) -> Routes<'_> {
        if self.netbird {
            return Routes::NetBird(std::slice::from_ref(&self.peer));
        }
        if self.id() == ProviderId::Tailscale {
            return Routes::Tailscale(std::slice::from_ref(&self.peer));
        }
        Routes::WireGuard {
            peer_id: &self.peer.id,
            allowed_ips: "192.0.2.1/32",
        }
    }
    fn activate(&mut self, _: &Target, _: [Mapping; 3]) -> Result<(), String> {
        Ok(())
    }
    fn prepare(&mut self, _: &Target, _: [Mapping; 6]) -> Result<(), String> {
        self.prepared = true;
        Ok(())
    }
    fn ensure_port(&mut self, target: &Target, mapping: Mapping) -> Result<(), String> {
        if mapping.protocol == Udp {
            assert!(self.prepared);
            assert_eq!(target.peer_id, "fixture");
            if let Some(expected) = self.setup.pop_front() {
                return if (mapping.local, mapping.remote) != expected {
                    Err("unexpected SETUP port".into())
                } else if self.refuse == Some(mapping.remote) {
                    Err("fixture refused SETUP".into())
                } else {
                    Ok(())
                };
            }
            if self.netbird {
                return Err("NetBird SETUP already complete".into());
            }
            if mapping.remote == 53002 {
                return Err("fixture refused listener".into());
            }
            assert_eq!((mapping.local, mapping.remote), (53001, 53001));
        }
        Ok(())
    }
    fn deactivate(&mut self, _: &Target) {}
}

#[cfg(feature = "test-switch-rtsp")]
pub fn refused(host: &super::Host, channel: usize) {
    use super::{media, rtsp, Duration, Instant};
    let protocol = Protocol::SeparateInput;
    let sockets = [
        media::Socket::bind(),
        media::Socket::bind(),
        media::Socket::bind(),
    ];
    let ports = sockets.each_ref().map(media::Socket::port);
    let mut server = rtsp::Server::bind(ports, protocol);
    let (endpoint, manager) = endpoint(protocol, host, server.port(), ports, Some(ports[channel]));
    let probe = media::Probe::default();
    let (mut owner, client, _, _) = host.start(
        endpoint,
        protocol,
        server.port(),
        probe.clone(),
        probe.clone(),
    );
    let deadline = Instant::now() + Duration::from_secs(8);
    while !owner.finished() {
        assert!(Instant::now() < deadline, "RTSP did not fail closed");
        assert!(!server.poll(), "refused SETUP reached PLAY");
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(owner.host_accepted());
    assert!(owner.features().is_none());
    assert_eq!(
        owner.stop().unwrap_err().downcast_ref(),
        Some(&artemis_stream::Error::Start(-1))
    );
    // STAGE_RTSP_HANDSHAKE in the pinned Limelight.h.
    assert!(owner
        .events()
        .any(|event| event == artemis_stream::Event::StageFailed { stage: 4, code: -1 }));
    server.check_refused(channel);
    // The native owner has joined all ping threads. Even the first UDP
    // packet must not have reached the refused listener or a later one.
    for socket in &sockets[channel..] {
        assert!(socket.ping().is_none());
    }
    let seen = probe.0.lock().unwrap();
    assert!(seen.audio.is_empty() && seen.video.is_empty());
    drop(client);
    assert!(!manager.unwrap().has_route());
}
