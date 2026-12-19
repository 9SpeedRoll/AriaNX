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
    fn poll(&mut self) {}
    fn routes(&self) -> Routes<'_>;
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
    references: usize,
    prepared: bool,
}

#[derive(Default)]
struct State {
    selected: ProviderId,
    status: TunnelStatus,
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
        let status = if id == ProviderId::Off {
            TunnelStatus::Disabled
        } else if let Some(slot) = self.0.providers.get(&id) {
            let mut provider = slot.lock().unwrap();
            if !provider.available() {
                TunnelStatus::Unavailable
            } else {
                self.0.state.lock().unwrap().status = TunnelStatus::Starting;
                match provider.start() {
                    Ok(()) => TunnelStatus::Running,
                    Err(reason) => TunnelStatus::Error(reason),
                }
            }
        } else {
            TunnelStatus::MissingProvider
        };
        self.0.state.lock().unwrap().status = status.clone();
        save(self.selection());
        status
    }

    fn invalidate(&self, selected: ProviderId) -> Option<ProviderId> {
        let mut state = self.0.state.lock().unwrap();
        let old = state.active();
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
        self.is_active()
            .then_some(self.dial.as_str())
            .ok_or(RouteError::Stale)
    }

    pub fn prepare_for_streaming(&self) -> Result<(), RouteError> {
        let inner = &self.manager.0;
        let mut provider = inner.providers[&self.token.provider].lock().unwrap();
        let udp = {
            let mut state = inner.state.lock().unwrap();
            let entry = state.entry(&self.token).ok_or(RouteError::Stale)?;
            // NetBird restarts its UDP relays on every new launch.
            if entry.prepared && self.token.provider != ProviderId::NetBird {
                return Ok(());
            }
            entry.ports.udp()
        };
        provider
            .prepare(&self.token, udp)
            .map_err(RouteError::Refused)?;
        inner
            .state
            .lock()
            .unwrap()
            .entry(&self.token)
            .ok_or(RouteError::Stale)?
            .prepared = true;
        Ok(())
    }

    /// Returns the local listener to dial for a negotiated destination.
    pub fn ensure_port(
        &self,
        protocol: Protocol,
        local: u16,
        remote: u16,
    ) -> Result<u16, RouteError> {
        let inner = &self.manager.0;
        let mut provider = inner.providers[&self.token.provider].lock().unwrap();
        let mut ports = inner
            .state
            .lock()
            .unwrap()
            .entry(&self.token)
            .ok_or(RouteError::Stale)?
            .ports
            .clone();
        let mapping = ports.negotiate(protocol, local, remote);
        if mapping.local == 0 {
            return Ok(0);
        }
        provider
            .ensure_port(&self.token, mapping)
            .map_err(RouteError::Refused)?;
        inner
            .state
            .lock()
            .unwrap()
            .entry(&self.token)
            .ok_or(RouteError::Stale)?
            .ports = ports;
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
