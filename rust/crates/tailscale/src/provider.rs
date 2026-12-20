//! Deterministic control events and overlay plans. No worker, sockets or VPN backend.
#[cfg(not(target_os = "horizon"))]
use crate::state::StateStore;
use crate::{
    control::{Directory, Route},
    path::endpoint,
    Key, Result,
};
use artemis_remote::ports::{tcp_ports, udp_ports, HTTP};
#[cfg(not(target_os = "horizon"))]
use std::{fs, io::Read};
use std::{net::SocketAddrV4, time::Duration};

/// This offline model never serves as a live provider. Native availability
/// is checked by the feature-gated NativeProvider::open factory.
pub const LIVE_AVAILABLE: bool = false;
#[derive(Default, Debug, PartialEq, Eq, Clone, Copy)]
pub enum Status {
    #[default]
    Stopped,
    NeedsAuthentication,
    Connecting,
    Connected,
    Ready,
    Error,
}

#[derive(Debug)]
pub struct Plan {
    pub route: Route,
    node_key: Key,
    disco_key: Option<Key>,
    pub base: u16,
    pub tcp: Vec<u16>,
    pub udp: Vec<u16>,
    pub streaming: bool,
    pub probe_direct: bool,
}
impl Plan {
    pub fn ensure_port(&mut self, local: u16, remote: u16, udp: bool) {
        let port = if remote == 0 { local } else { remote };
        let ports = if udp { &mut self.udp } else { &mut self.tcp };
        if port != 0 && !ports.contains(&port) {
            ports.push(port);
        }
    }
    pub fn prepare(&mut self) {
        for port in udp_ports(self.base) {
            self.ensure_port(port, 0, true);
        }
        self.streaming = true;
    }
}

#[cfg(not(target_os = "horizon"))]
impl StateStore {
    pub fn home_derp(&self) -> Option<u16> {
        let mut s = String::new();
        fs::File::open(self.sidecar(".homederp"))
            .ok()?
            .take(32)
            .read_to_string(&mut s)
            .ok()?;
        s.trim().parse().ok().filter(|r| *r != 0)
    }
    pub fn save_home_derp(&self, region: u16) -> Result<()> {
        if region == 0 {
            return Err("invalid home region");
        }
        fs::write(self.sidecar(".homederp"), format!("{region}\n"))
            .map_err(|_| "cannot write home region")
    }
}

#[derive(Default)]
pub struct OfflineProvider {
    status: Status,
    directory: Directory,
    home: Option<u16>,
    active: Option<Plan>,
    productive: bool,
    retry_seconds: u64,
    use_auth: bool,
}
impl OfflineProvider {
    pub fn status(&self) -> Status {
        self.status
    }
    pub fn directory(&self) -> &Directory {
        &self.directory
    }
    pub fn active(&self) -> Option<&Plan> {
        self.active.as_ref()
    }
    pub fn home_derp(&self) -> Option<u16> {
        self.home
    }
    pub fn needs_login_key(&self) -> bool {
        self.use_auth
    }

    /// Model an initial connect without receiving credentials.
    pub fn start(&mut self, has_login_key: bool, hint: Option<u16>) -> Result<()> {
        if self.status != Status::Stopped {
            return Err("provider already started");
        }
        self.status = Status::Connecting;
        self.use_auth = has_login_key;
        self.home = hint.filter(|h| *h != 0);
        Ok(())
    }
    pub fn connected(&mut self) -> Result<()> {
        if self.status != Status::Connecting {
            return Err("no connection pending");
        }
        self.status = Status::Connected;
        self.use_auth = false;
        Ok(())
    }
    pub fn update(&mut self, bytes: &[u8]) -> Result<()> {
        if !matches!(self.status, Status::Connected | Status::Ready) {
            return Err("control not connected");
        }
        if let Err(err) = self.directory.apply_control(bytes) {
            self.active = None;
            self.status = Status::Error;
            return Err(err);
        }
        self.productive = true;
        self.retry_seconds = 1;
        if self.directory.local().is_some() {
            self.status = Status::Ready;
        }
        if self.home.is_none() {
            self.home = self.directory.default_region();
        }
        if self.active.as_ref().is_some_and(|plan| {
            let Some(peer) = self.directory.peers().get(&plan.route.peer_id) else {
                return true;
            };
            peer.node_key != plan.node_key
                || (plan.probe_direct && peer.disco_key != plan.disco_key)
                || peer.home_derp == 0
                || self.directory.regions().is_empty()
                || self.directory.resolve(plan.route.target).as_ref() != Some(&plan.route)
        }) {
            self.active = None;
        }
        Ok(())
    }
    /// The caller drives time. A productive session preserves its active route during retries.
    pub fn disconnected(&mut self) -> Option<Duration> {
        if !matches!(
            self.status,
            Status::Connecting | Status::Connected | Status::Ready
        ) {
            return None;
        }
        if !self.productive {
            self.status = if self.status == Status::Connecting && !self.use_auth {
                Status::NeedsAuthentication
            } else {
                Status::Error
            };
            self.use_auth = false;
            return None;
        }
        self.status = Status::Connecting;
        let wait = Duration::from_secs(self.retry_seconds);
        self.retry_seconds = (self.retry_seconds * 2).min(30);
        Some(wait)
    }

    /// Plan a loopback proxy. Direct probes are opt-in and always require a relay.
    pub fn activate(
        &mut self,
        target: &str,
        direct_enabled: bool,
        has_local_disco: bool,
    ) -> Result<&mut Plan> {
        if self.status != Status::Ready {
            return Err("provider not ready");
        }
        let addr = endpoint(target)
            .or_else(|| Some(SocketAddrV4::new(target.parse().ok()?, HTTP)))
            .ok_or("invalid IPv4 target")?;
        let route = self
            .directory
            .resolve(*addr.ip())
            .ok_or("no matching peer")?;
        let peer = &self.directory.peers()[&route.peer_id];
        if peer.node_key == [0; 32] || peer.home_derp == 0 || self.directory.regions().is_empty() {
            return Err("peer key or relay unavailable");
        }
        let base = addr.port();
        self.home = Some(peer.home_derp);
        let probe_direct =
            direct_enabled && has_local_disco && peer.disco_key.is_some_and(|k| k != [0; 32]);
        if self
            .active
            .as_ref()
            .is_none_or(|p| p.route != route || p.base != base || p.probe_direct != probe_direct)
        {
            self.active = Some(Plan {
                route,
                node_key: peer.node_key,
                disco_key: peer.disco_key,
                base,
                tcp: tcp_ports(base).to_vec(),
                udp: Vec::new(),
                streaming: false,
                probe_direct,
            });
        }
        Ok(self.active.as_mut().unwrap())
    }
    pub fn deactivate(&mut self) {
        self.active = None;
    }
    pub fn stop(&mut self) {
        *self = Self::default();
    }
}
