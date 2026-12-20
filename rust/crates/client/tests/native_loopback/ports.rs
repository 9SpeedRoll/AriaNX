//! Desktop common-c has no Switch UDP callback. Exercise the same resolver
//! in synchronous video setup and cleanup on the real connection owner.
use super::Protocol;
use artemis_client::control::Endpoint;
use artemis_remote::{
    ports::{Mapping, Protocol::Udp, LOOPBACK},
    Manager, Peer, Provider, ProviderId, Routes, StreamPorts, Target, TunnelStatus,
};

pub fn check_binding() -> bool {
    assert_eq!(StreamPorts::resolve(LOOPBACK, 47998, 53001), Ok(53001));
    assert!(StreamPorts::resolve("192.0.2.1", 47998, 53001).is_err());
    // Both sessions dial localhost. Only the tunnel must see the provider
    // refusal, so binding either session by address alone fails the test.
    StreamPorts::resolve(LOOPBACK, 47998, 53002).is_err()
}

pub fn endpoint(protocol: Protocol, direct: &Endpoint) -> (Endpoint, Option<Manager>) {
    if protocol == Protocol::EncryptedControl {
        return (direct.clone(), None);
    }
    let tunnel = Tunnel {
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
    let mut endpoint = Endpoint::from_lease(lease).unwrap();
    // Use the fixture's ephemeral HTTP port. TLS and RTSP ports come from
    // discovery and launch. The leased peer identity stays on the tunnel.
    endpoint.address = format!("192.0.2.1:{}", direct.address.http_port())
        .parse()
        .unwrap();
    (endpoint, Some(manager))
}

struct Tunnel {
    prepared: bool,
    peer: Peer,
}

impl Provider for Tunnel {
    fn id(&self) -> ProviderId {
        if cfg!(feature = "switch-tailscale") {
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
            if mapping.remote == 53002 {
                return Err("fixture refused listener".into());
            }
            assert_eq!((mapping.local, mapping.remote), (53001, 53001));
        }
        Ok(())
    }
    fn deactivate(&mut self, _: &Target) {}
}
