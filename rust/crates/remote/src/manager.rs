use crate::adapters::{NetBirdPumpReport, NetBirdWatchdog};
use crate::ports::{parse_host, Mapping, PortMap, Protocol, HTTP, LOOPBACK};
use crate::{Peer, ProviderId, Routes, Selection, Target, TunnelStatus};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// Blocking integration boundary. Run calls on a worker thread. Implementations
/// must clean up partial starts on failure and tear down all routes on stop.
/// Only report available for a usable backend (including Tailscale's live gate).
/// Bind activation to the authenticated peer ID even if its IP was recycled.
pub trait Provider: Send {
    fn id(&self) -> ProviderId;
    fn available(&self) -> bool;
    fn start(&mut self) -> Result<(), String>;
    fn stop(&mut self);
    /// Only the live NetBird adapter supplies this session's diagnostic handle.
    fn netbird_watchdog(&self) -> Option<NetBirdWatchdog> {
        None
    }
    fn poll(&mut self) {}
    fn refresh_peers(&mut self) {}
    fn link_changed(&mut self, _online: bool) {}
    fn local_address(&self) -> Option<std::net::Ipv4Addr> {
        None
    }
    fn ready(&self) -> bool {
        true
    }
    /// A negative route lookup permits direct traffic only after the provider
    /// has a usable table. Dynamic SDKs should also check the live snapshot.
    fn routes_authoritative(&self) -> bool {
        self.ready()
            && match self.routes() {
                Routes::WireGuard {
                    peer_id,
                    allowed_ips,
                } => !peer_id.trim().is_empty() && !allowed_ips.trim().is_empty(),
                table => !table.peers().is_empty(),
            }
    }
    /// Check the current SDK binding, including before sharing an open proxy.
    fn authorized(&self, _target: &Target) -> bool {
        true
    }
    fn routes(&self) -> Routes<'_>;
    /// Current authoritative table for direct host requests at applet exit.
    /// Use only local reads and try-locks. If freshness cannot be confirmed
    /// without waiting for a worker, SDK or network, decline the request.
    fn exit_routes(&self) -> Option<Routes<'_>> {
        None
    }
    fn exclusive(&self) -> bool {
        true
    }
    fn activate(&mut self, target: &Target, tcp: [Mapping; 3]) -> Result<(), String>;
    fn prepare(&mut self, target: &Target, udp: [Mapping; 6]) -> Result<(), String>;
    fn ensure_port(&mut self, target: &Target, port: Mapping) -> Result<(), String>;
    fn deactivate(&mut self, target: &Target);
}

#[derive(Debug, PartialEq, Eq)]
pub enum RouteError {
    InvalidTarget,
    Stale,
    WrongProvider,
    UnknownPeer,
    WrongPeer,
    MissingIdentity,
    Refused(String),
}

struct Entry {
    // Arc allocation identity is the lease token. An old lease keeps its
    // allocation alive even across restart and replacement of the same key.
    target: Arc<Target>,
    ports: PortMap,
    tcp: HashMap<u16, u16>,
    references: usize,
    prepared: bool,
}

#[derive(Default)]
struct State {
    selected: ProviderId,
    status: TunnelStatus,
    netbird_watchdog: Option<NetBirdWatchdog>,
    generation: u64,
    routes: Vec<Entry>,
}

impl State {
    fn active(&self) -> Option<ProviderId> {
        (self.status == TunnelStatus::Running).then_some(self.selected)
    }

    fn selection(&self) -> Selection {
        Selection {
            provider: self.selected,
            wireguard_enabled: self.active() == Some(ProviderId::WireGuard),
        }
    }

    fn entry(&mut self, token: &Arc<Target>) -> Option<&mut Entry> {
        self.routes
            .iter_mut()
            .find(|e| Arc::ptr_eq(&e.target, token))
    }
}

struct Inner {
    // Selection transactions serialize with each other. Never wait for a
    // provider or invoke external code with the bookkeeping mutex held.
    lifecycle: Mutex<()>,
    providers: HashMap<ProviderId, Mutex<Box<dyn Provider>>>,
    state: Mutex<State>,
}

impl Drop for Inner {
    fn drop(&mut self) {
        if let Some(id) = self.state.get_mut().unwrap().active() {
            self.providers
                .get_mut(&id)
                .unwrap()
                .get_mut()
                .unwrap()
                .stop();
        }
    }
}

#[derive(Clone)]
pub struct Manager(Arc<Inner>);

impl Manager {
    /// A registry is immutable once shared. Reject duplicates and the Off sentinel.
    pub fn new(providers: Vec<Box<dyn Provider>>) -> Result<Self, ProviderId> {
        let mut registry = HashMap::new();
        for provider in providers {
            let id = provider.id();
            if id == ProviderId::Off || registry.insert(id, Mutex::new(provider)).is_some() {
                return Err(id);
            }
        }
        Ok(Self(Arc::new(Inner {
            lifecycle: Mutex::new(()),
            providers: registry,
            state: Mutex::default(),
        })))
    }

    pub fn selection(&self) -> Selection {
        self.0.state.lock().unwrap().selection()
    }
    pub fn status(&self) -> TunnelStatus {
        self.0.state.lock().unwrap().status.clone()
    }
    pub fn active_provider(&self) -> Option<ProviderId> {
        self.0.state.lock().unwrap().active()
    }
    /// Nonblocking, including while a peer refresh is waiting for the SDK.
    /// The session handle is revoked before stopping the old provider.
    pub fn take_netbird_pump_report(&self) -> Option<NetBirdPumpReport> {
        self.0
            .state
            .try_lock()
            .ok()?
            .netbird_watchdog
            .as_ref()?
            .take()
    }
    /// Includes pending activation so discovery probes can yield to user sessions.
    pub fn has_route(&self) -> bool {
        !self.0.state.lock().unwrap().routes.is_empty()
    }

    pub fn available(&self, id: ProviderId) -> bool {
        id == ProviderId::Off
            || self
                .0
                .providers
                .get(&id)
                .is_some_and(|slot| slot.lock().unwrap().available())
    }

    /// Save the desired selection before blocking on teardown/start. Retain it
    /// on failure for editing. Selecting the same provider reloads its config.
    /// The save callback may read state but must not start a lifecycle operation.
    pub fn select(&self, id: ProviderId, mut save: impl FnMut(Selection)) -> TunnelStatus {
        let _lifecycle = self.0.lifecycle.lock().unwrap();
        let previous = self.invalidate(id);
        save(self.selection());
        if let Some(old) = previous {
            self.0.providers[&old].lock().unwrap().stop();
        }
        let mut watchdog = None;
        let status = if id == ProviderId::Off {
            TunnelStatus::Disabled
        } else if let Some(slot) = self.0.providers.get(&id) {
            let mut provider = slot.lock().unwrap();
            if !provider.available() {
                TunnelStatus::Unavailable
            } else {
                self.0.state.lock().unwrap().status = TunnelStatus::Starting;
                match provider.start() {
                    Ok(()) => {
                        if id == ProviderId::NetBird {
                            watchdog = provider.netbird_watchdog();
                        }
                        TunnelStatus::Running
                    }
                    Err(reason) => TunnelStatus::Error(reason),
                }
            }
        } else {
            TunnelStatus::MissingProvider
        };
        {
            let mut state = self.0.state.lock().unwrap();
            state.status = status.clone();
            state.netbird_watchdog = watchdog;
        }
        save(self.selection());
        status
    }

    fn invalidate(&self, selected: ProviderId) -> Option<ProviderId> {
        let mut state = self.0.state.lock().unwrap();
        let old = state.active();
        state.netbird_watchdog = None;
        state.selected = selected;
        state.generation += 1;
        state.status = if selected == ProviderId::Off {
            TunnelStatus::Disabled
        } else {
            TunnelStatus::Stopped
        };
        state.routes.clear();
        old
    }

    pub fn disconnect(&self, save: impl FnOnce(Selection)) {
        let _lifecycle = self.0.lifecycle.lock().unwrap();
        if let Some(old) = self.invalidate(self.selection().provider) {
            self.0.providers[&old].lock().unwrap().stop();
        }
        save(self.selection());
    }

    pub fn poll(&self) {
        for slot in self.0.providers.values() {
            slot.lock().unwrap().poll();
        }
    }

    fn with_active<R>(&self, callback: impl FnOnce(&mut dyn Provider) -> R) -> Option<R> {
        let (id, generation) = {
            let state = self.0.state.lock().unwrap();
            (state.active()?, state.generation)
        };
        let mut provider = self.0.providers[&id].lock().unwrap();
        if self.0.state.lock().unwrap().generation != generation {
            return None;
        }
        let result = callback(provider.as_mut());
        (self.0.state.lock().unwrap().generation == generation).then_some(result)
    }

    pub fn local_address(&self) -> Option<std::net::Ipv4Addr> {
        self.with_active(|p| p.local_address()).flatten()
    }

    pub fn ready(&self) -> bool {
        self.with_active(|p| p.ready()).unwrap_or(false)
    }

    pub fn routes_authoritative(&self) -> bool {
        self.with_active(|p| p.routes_authoritative())
            .unwrap_or(false)
    }

    pub fn link_changed(&self, online: bool) {
        self.with_active(|p| p.link_changed(online));
    }

    /// Blocking. Revoke any proxies whose authenticated owner disappeared.
    pub fn refresh_peers(&self) {
        self.with_active(|provider| {
            provider.refresh_peers();
            let targets: Vec<_> = self
                .0
                .state
                .lock()
                .unwrap()
                .routes
                .iter()
                .map(|e| e.target.clone())
                .collect();
            for token in targets {
                self.check_binding(provider, &token).ok();
            }
        });
    }

    fn retire(&self, provider: &mut dyn Provider, token: &Arc<Target>) {
        self.0
            .state
            .lock()
            .unwrap()
            .routes
            .retain(|e| !Arc::ptr_eq(&e.target, token));
        provider.deactivate(token);
    }

    fn check_binding(
        &self,
        provider: &mut dyn Provider,
        token: &Arc<Target>,
    ) -> Result<(), RouteError> {
        if self.0.state.lock().unwrap().entry(token).is_none() {
            return Err(RouteError::Stale);
        }
        if !provider.authorized(token) {
            self.retire(provider, token);
            return Err(RouteError::WrongPeer);
        }
        if self.0.state.lock().unwrap().entry(token).is_none() {
            return Err(RouteError::Stale);
        }
        Ok(())
    }

    pub fn peers(&self) -> Vec<Peer> {
        let Some(id) = self.active_provider() else {
            return vec![];
        };
        let provider = self.0.providers[&id].lock().unwrap();
        if self.active_provider() != Some(id) {
            return vec![];
        }
        let routes = provider.routes();
        if routes.provider() == id {
            routes.peers().to_vec()
        } else {
            vec![]
        }
    }

    /// Read-only route ownership check for direct host sockets and Wake-on-LAN.
    /// Never start a proxy here: an exclusive provider would evict the stream.
    pub fn owns_ip(&self, ip: std::net::IpAddr) -> Result<bool, RouteError> {
        Ok(self.route_owner(ip)?.is_some())
    }

    /// Recheck a direct path without waiting for a provider during teardown.
    /// An unresolved name is only valid if the path was opened without a VPN.
    pub fn allows_direct_exit(&self, pinned: Option<std::net::IpAddr>) -> bool {
        // Selection and disconnect take this mutex before invalidating a
        // generation. Never observe a transient Stopped state between them.
        let Ok(_selection) = self.0.lifecycle.try_lock() else {
            return false;
        };
        let Ok(state) = self.0.state.try_lock() else {
            return false;
        };
        let Some(id) = state.active() else {
            return pinned.is_none() && state.status != TunnelStatus::Starting;
        };
        drop(state);
        let Some(ip) = pinned else {
            return false;
        };
        let Ok(provider) = self.0.providers[&id].try_lock() else {
            return false;
        };
        provider.exit_routes().is_some_and(|routes| {
            routes.provider() == id
                && routes
                    .resolve(&ip.to_canonical().to_string(), None)
                    .is_none()
        })
    }

    /// Snapshot the peer for confirmation without replacing the active relay.
    /// Call acquire_peer with this exact identity after confirmation.
    pub fn route_owner(&self, ip: std::net::IpAddr) -> Result<Option<Target>, RouteError> {
        let active = {
            let state = self.0.state.lock().unwrap();
            if state.status == TunnelStatus::Starting {
                return Err(RouteError::Stale);
            }
            let Some(active) = state.active() else {
                return Ok(None);
            };
            active
        };
        self.with_active(|provider| {
            if !provider.routes_authoritative() {
                return Err(RouteError::Stale);
            }
            let routes = provider.routes();
            if routes.provider() != active {
                return Err(RouteError::WrongProvider);
            }
            Ok(routes.resolve(&ip.to_canonical().to_string(), None))
        })
        .ok_or(RouteError::Stale)?
    }

    /// Ordinary host lookup only. Ok(None) permits a direct connection.
    /// For a saved or explicitly selected VPN peer, use acquire_peer instead.
    pub fn acquire(&self, address: &str) -> Result<Option<Lease>, RouteError> {
        self.acquire_inner(address, None)
    }

    /// Require an authenticated binding, including for subnet routes. A
    /// missing peer or a recycled address can never authorize direct dialing.
    pub fn acquire_peer(
        &self,
        provider: ProviderId,
        peer_id: &str,
        address: &str,
    ) -> Result<Lease, RouteError> {
        if peer_id.trim().is_empty() {
            return Err(RouteError::MissingIdentity);
        }
        self.acquire_inner(address, Some((provider, peer_id)))?
            .ok_or(RouteError::UnknownPeer)
    }

    fn acquire_inner(
        &self,
        address: &str,
        expected: Option<(ProviderId, &str)>,
    ) -> Result<Option<Lease>, RouteError> {
        let (host, port) = parse_host(address).ok_or(RouteError::InvalidTarget)?;
        if host.is_empty() {
            return if expected.is_some() {
                Err(RouteError::InvalidTarget)
            } else {
                Ok(None)
            };
        }
        let (id, generation) = {
            let state = self.0.state.lock().unwrap();
            if expected.is_some_and(|(id, _)| state.active() != Some(id)) {
                return Err(RouteError::WrongProvider);
            }
            if state.status == TunnelStatus::Starting {
                return Err(RouteError::Stale);
            }
            let Some(id) = state.active() else {
                return Ok(None);
            };
            (id, state.generation)
        };
        let mut provider = self.0.providers[&id].lock().unwrap();
        if self.0.state.lock().unwrap().generation != generation {
            return Err(RouteError::Stale);
        }
        let routes = provider.routes();
        if routes.provider() != id {
            return Err(RouteError::WrongProvider);
        }
        let Some(target) = routes.resolve(host, port) else {
            if expected.is_none() && !provider.routes_authoritative() {
                return Err(RouteError::Stale);
            }
            // A concurrent disconnect must not turn a route lookup on an
            // obsolete provider into permission to dial directly.
            return if self.0.state.lock().unwrap().generation == generation {
                Ok(None)
            } else {
                Err(RouteError::Stale)
            };
        };
        if target.peer_id.trim().is_empty() {
            return Err(RouteError::MissingIdentity);
        }
        if expected.is_some_and(|(_, peer)| peer != target.peer_id) {
            return Err(RouteError::WrongPeer);
        }
        let dial = match (id, port) {
            (ProviderId::NetBird, _) | (_, None) => LOOPBACK.to_owned(),
            (_, Some(p)) => format!("{LOOPBACK}:{p}"),
        };
        let exclusive = provider.exclusive();
        let token = Arc::new(target);
        let ports = PortMap::new(id, port.unwrap_or(HTTP));
        let tcp = ports.tcp();
        let retired = {
            let mut state = self.0.state.lock().unwrap();
            if state.generation != generation {
                return Err(RouteError::Stale);
            }
            if let Some(entry) = state.routes.iter_mut().find(|e| e.target == token) {
                let token = entry.target.clone();
                drop(state);
                self.check_binding(provider.as_mut(), &token)?;
                let mut state = self.0.state.lock().unwrap();
                let entry = state.entry(&token).ok_or(RouteError::Stale)?;
                entry.references += 1;
                return Ok(Some(Lease {
                    manager: self.clone(),
                    token: entry.target.clone(),
                    dial,
                }));
            }
            let retired = if exclusive {
                std::mem::take(&mut state.routes)
            } else {
                vec![]
            };
            state.routes.push(Entry {
                target: token.clone(),
                ports,
                tcp: HashMap::new(),
                references: 1,
                prepared: false,
            });
            retired
        };
        for entry in retired {
            provider.deactivate(&entry.target);
        }
        let result = provider.activate(&token, tcp);
        let mut state = self.0.state.lock().unwrap();
        if state.generation != generation {
            drop(state);
            if result.is_ok() {
                provider.deactivate(&token);
            }
            return Err(RouteError::Stale);
        }
        if let Err(reason) = result {
            state.routes.retain(|e| !Arc::ptr_eq(&e.target, &token));
            return Err(RouteError::Refused(if reason.is_empty() {
                format!("tunnel route refused for peer {}", token.peer_id)
            } else {
                reason
            }));
        }
        Ok(Some(Lease {
            manager: self.clone(),
            token,
            dial,
        }))
    }
}

/// Keep alive from pairing through stream teardown. A new acquisition of the
/// same route shares it. Dropping the last live lease releases the proxy.
#[must_use]
pub struct Lease {
    manager: Manager,
    token: Arc<Target>,
    dial: String,
}

impl Lease {
    pub fn target(&self) -> &Target {
        &self.token
    }
    pub fn is_active(&self) -> bool {
        self.manager
            .0
            .state
            .lock()
            .unwrap()
            .entry(&self.token)
            .is_some()
    }
    pub fn connect_address(&self) -> Result<&str, RouteError> {
        let mut provider = self.manager.0.providers[&self.token.provider]
            .lock()
            .unwrap();
        self.manager.check_binding(provider.as_mut(), &self.token)?;
        Ok(&self.dial)
    }

    pub fn prepare_for_streaming(&self) -> Result<(), RouteError> {
        let inner = &self.manager.0;
        let mut provider = inner.providers[&self.token.provider].lock().unwrap();
        self.manager.check_binding(provider.as_mut(), &self.token)?;
        let udp = {
            let mut state = inner.state.lock().unwrap();
            let entry = state.entry(&self.token).ok_or(RouteError::Stale)?;
            // NetBird restarts its UDP relays on every new launch.
            if entry.prepared && self.token.provider != ProviderId::NetBird {
                return Ok(());
            }
            // A restart tears down existing listeners even if the new ones fail.
            entry.prepared = false;
            entry.ports.udp()
        };
        if let Err(reason) = provider.prepare(&self.token, udp) {
            // wg_nx opens UDP ports sequentially and has no UDP-only rollback.
            // Retire the whole relay, including every shared lease, on failure.
            if self.token.provider == ProviderId::WireGuard {
                self.manager.retire(provider.as_mut(), &self.token);
            } else {
                self.manager.check_binding(provider.as_mut(), &self.token)?;
            }
            return Err(RouteError::Refused(reason));
        }
        self.manager.check_binding(provider.as_mut(), &self.token)?;
        inner
            .state
            .lock()
            .unwrap()
            .entry(&self.token)
            .ok_or(RouteError::Stale)?
            .prepared = true;
        Ok(())
    }

    pub(crate) fn check_stream_ready(&self) -> Result<(), RouteError> {
        self.connect_address()?;
        let mut state = self.manager.0.state.lock().unwrap();
        if !state.entry(&self.token).ok_or(RouteError::Stale)?.prepared {
            return Err(RouteError::Refused(
                "UDP relays have not been prepared".into(),
            ));
        }
        Ok(())
    }

    /// A lease can only provide loopback listeners. Direct sessions handle
    /// their own advertisements without borrowing a tunnel.
    pub fn proxy_udp_port(
        &self,
        address: &str,
        local: u16,
        remote: u16,
    ) -> Result<u16, RouteError> {
        if address != LOOPBACK {
            return Err(RouteError::InvalidTarget);
        }
        self.map_port(Protocol::Udp, local, remote, true)
    }

    /// Returns the local listener to dial for a negotiated destination.
    pub fn ensure_port(
        &self,
        protocol: Protocol,
        local: u16,
        remote: u16,
    ) -> Result<u16, RouteError> {
        self.map_port(protocol, local, remote, false)
    }

    /// Exit may only reuse an established control connection's destination.
    /// Do not wait on SDK locks or create a new mapping during applet teardown.
    /// The caller must still authenticate the peer over pinned TLS.
    pub fn has_stream_tcp(&self, local: u16, remote: u16) -> bool {
        let Ok(_selection) = self.manager.0.lifecycle.try_lock() else {
            return false;
        };
        let Ok(provider) = self.manager.0.providers[&self.token.provider].try_lock() else {
            return false;
        };
        // Revalidate the peer, including the subnet router, before reusing a
        // cached listener. The SDK may have reassigned it since the last poll.
        let Some((host, port)) = parse_host(&self.token.address) else {
            return false;
        };
        if provider
            .exit_routes()
            .and_then(|r| r.resolve(host, port))
            .as_ref()
            != Some(self.token.as_ref())
        {
            return false;
        }
        let Ok(mut state) = self.manager.0.state.try_lock() else {
            return false;
        };
        // A successful HTTPS launch may be followed by a failed UDP setup.
        // Only the matching live TCP mapping is needed for a pinned quit.
        state.active() == Some(self.token.provider)
            && state
                .entry(&self.token)
                .is_some_and(|entry| entry.tcp.get(&local) == Some(&remote))
    }

    fn map_port(
        &self,
        protocol: Protocol,
        local: u16,
        remote: u16,
        require_prepared: bool,
    ) -> Result<u16, RouteError> {
        let inner = &self.manager.0;
        let mut provider = inner.providers[&self.token.provider].lock().unwrap();
        self.manager.check_binding(provider.as_mut(), &self.token)?;
        let (ports, mapping) = {
            let mut state = inner.state.lock().unwrap();
            let entry = state.entry(&self.token).ok_or(RouteError::Stale)?;
            if require_prepared && !entry.prepared {
                return Err(RouteError::Stale);
            }
            let mut ports = entry.ports.clone();
            let mapping = ports.negotiate(protocol, local, remote);
            if protocol == Protocol::Tcp {
                entry.tcp.remove(&mapping.local);
            }
            (ports, mapping)
        };
        if mapping.local == 0 {
            return Ok(0);
        }
        provider
            .ensure_port(&self.token, mapping)
            .map_err(RouteError::Refused)?;
        // Mapping may block while credentials or the authenticated peer change.
        self.manager.check_binding(provider.as_mut(), &self.token)?;
        let mut state = inner.state.lock().unwrap();
        let entry = state.entry(&self.token).ok_or(RouteError::Stale)?;
        entry.ports = ports;
        if protocol == Protocol::Tcp {
            entry.tcp.insert(mapping.local, mapping.remote);
        }
        Ok(mapping.local)
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        let inner = &self.manager.0;
        if !self.is_active() {
            return;
        }
        let mut provider = inner.providers[&self.token.provider].lock().unwrap();
        let mut state = inner.state.lock().unwrap();
        let Some(entry) = state.entry(&self.token) else {
            return;
        };
        entry.references -= 1;
        if entry.references == 0 {
            state
                .routes
                .retain(|e| !Arc::ptr_eq(&e.target, &self.token));
            drop(state);
            provider.deactivate(&self.token);
        }
    }
}
