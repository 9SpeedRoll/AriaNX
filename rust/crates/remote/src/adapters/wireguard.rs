use super::{Permit, SdkOwner};
use crate::{
    config::{wireguard_path, Secret, WireGuardConfig},
    ports::{parse_host, split_target, Mapping, Protocol},
    Provider, ProviderId, Routes, Target,
};
use std::{net::Ipv4Addr, path::PathBuf};

pub struct WireGuardSettings {
    pub working_dir: PathBuf,
    pub config_path: PathBuf,
}

pub trait WireGuardSdk: Send {
    type Tunnel: WireGuardTunnel;
    fn real_backend(&self) -> bool;
    /// The SDK must consume the config synchronously and own any copies.
    fn create(&mut self, config: &str) -> Option<Self::Tunnel>;
}

/// Drop destroys a tunnel, including one whose start failed.
pub trait WireGuardTunnel: Send {
    fn start(&mut self) -> bool;
    fn address(&self) -> Option<Ipv4Addr>;
    fn can_route(&self, host: Ipv4Addr) -> bool;
    fn activate(&mut self, key: &str) -> bool;
    fn prepare(&mut self, key: &str) -> bool;
    fn add_port(&mut self, key: &str, port: u16, protocol: Protocol) -> bool;
    fn deactivate(&mut self, key: &str);
}

struct Running<T> {
    tunnel: T,
    peer_id: String,
    allowed_ips: String,
    active: Option<Target>,
    // Fields drop in declaration order. Release only after tunnel destruction.
    _permit: Permit,
}

pub struct WireGuardProvider<S: WireGuardSdk> {
    owner: SdkOwner,
    sdk: S,
    settings: Box<dyn Fn() -> Option<WireGuardSettings> + Send>,
    running: Option<Running<S::Tunnel>>,
}

const PROXY_ERROR: &str = "artemis/settings/wireguard_proxy_failed";

impl<S: WireGuardSdk> WireGuardProvider<S> {
    pub fn new(
        owner: SdkOwner,
        sdk: S,
        settings: impl Fn() -> Option<WireGuardSettings> + Send + 'static,
    ) -> Self {
        Self {
            owner,
            sdk,
            settings: Box::new(settings),
            running: None,
        }
    }

    fn active(&mut self, t: &Target) -> Result<&mut S::Tunnel, String> {
        self.running
            .as_mut()
            .filter(|r| r.active.as_ref() == Some(t))
            .map(|r| &mut r.tunnel)
            .ok_or_else(|| PROXY_ERROR.into())
    }
}

impl<S: WireGuardSdk> Provider for WireGuardProvider<S> {
    fn id(&self) -> ProviderId {
        ProviderId::WireGuard
    }
    fn available(&self) -> bool {
        self.sdk.real_backend()
    }
    fn start(&mut self) -> Result<(), String> {
        self.stop();
        let settings = (self.settings)().ok_or("WireGuard is not selected")?;
        if !self.available() {
            return Err("artemis/settings/wireguard_status_unavailable".into());
        }
        let path = wireguard_path(&settings.working_dir, &settings.config_path);
        let text =
            Secret::read(&path).map_err(|_| "artemis/settings/wireguard_error_unreadable")?;
        if text.expose().is_empty() {
            return Err("artemis/settings/wireguard_error_unreadable".into());
        }
        let config = WireGuardConfig::parse(text.expose());
        config.validate().map_err(|p| p.i18n_key())?;
        let peer = &config.peers[0];
        let rejected = "artemis/settings/wireguard_error_rejected";
        // wg_nx takes a C string and supports only an IPv4 tunnel and an
        // IPv4/hostname endpoint. Avoid divergent parsing at the ABI boundary.
        if text.expose().contains('\0')
            || config
                .address
                .split('/')
                .next()
                .unwrap()
                .parse::<Ipv4Addr>()
                .is_err()
            || !parse_host(peer.endpoint)
                .is_some_and(|(host, port)| !host.contains(':') && port.is_some())
        {
            return Err(rejected.into());
        }
        let peer_id = format!("wireguard:{}", peer.public_key);
        let allowed_ips = peer.allowed_ips.to_owned();
        let permit = self.owner.claim()?;
        let mut tunnel = self.sdk.create(text.expose()).ok_or(rejected)?;
        drop(text);
        if !tunnel.start() {
            return Err("artemis/settings/wireguard_error_start_failed".into());
        }
        self.running = Some(Running {
            tunnel,
            peer_id,
            allowed_ips,
            active: None,
            _permit: permit,
        });
        Ok(())
    }
    fn stop(&mut self) {
        self.running = None;
    }
    fn ready(&self) -> bool {
        self.running.is_some()
    }
    fn local_address(&self) -> Option<Ipv4Addr> {
        self.running.as_ref()?.tunnel.address()
    }
    fn routes(&self) -> Routes<'_> {
        let (peer_id, allowed_ips) = self
            .running
            .as_ref()
            .map(|r| (r.peer_id.as_str(), r.allowed_ips.as_str()))
            .unwrap_or_default();
        Routes::WireGuard {
            peer_id,
            allowed_ips,
        }
    }
    fn exit_routes(&self) -> Option<Routes<'_>> {
        // Both readiness and AllowedIPs are immutable local configuration.
        self.routes_authoritative().then(|| self.routes())
    }
    fn authorized(&self, t: &Target) -> bool {
        let (host, port) = split_target(&t.address);
        self.routes().resolve(host, Some(port)).as_ref() == Some(t)
            && self
                .running
                .as_ref()
                .is_some_and(|r| r.tunnel.can_route(t.peer_address))
    }
    fn activate(&mut self, t: &Target, _tcp: [Mapping; 3]) -> Result<(), String> {
        if !self.authorized(t) {
            return Err(PROXY_ERROR.into());
        }
        let r = self.running.as_mut().unwrap();
        if r.active.is_some() {
            return Err(PROXY_ERROR.into());
        }
        if !r.tunnel.activate(&t.address) {
            r.tunnel.deactivate(&t.address);
            return Err(PROXY_ERROR.into());
        }
        r.active = Some(t.clone());
        Ok(())
    }
    fn prepare(&mut self, t: &Target, _udp: [Mapping; 6]) -> Result<(), String> {
        self.active(t)?
            .prepare(&t.address)
            .then_some(())
            .ok_or_else(|| PROXY_ERROR.into())
    }
    fn ensure_port(&mut self, t: &Target, port: Mapping) -> Result<(), String> {
        if port.local == 0 || port.local != port.remote {
            return Err(PROXY_ERROR.into());
        }
        self.active(t)?
            .add_port(&t.address, port.remote, port.protocol)
            .then_some(())
            .ok_or_else(|| PROXY_ERROR.into())
    }
    fn deactivate(&mut self, t: &Target) {
        if let Some(r) = self
            .running
            .as_mut()
            .filter(|r| r.active.as_ref() == Some(t))
        {
            r.tunnel.deactivate(&t.address);
            r.active = None;
        }
    }
}
