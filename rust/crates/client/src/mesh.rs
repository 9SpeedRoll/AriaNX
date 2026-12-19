//! Remote access runtime for the host browser. Only the lifecycle worker
//! starts or stops SDKs. Browser jobs own generation-bound route handles.
use crate::{control::Result, pair::Cancellation};
use artemis_discovery::{mdns, ordered_candidates, DiscoveryCandidate};
use artemis_remote::{
    adapters::{NetBirdSettings, WireGuardSettings},
    config::{wireguard_path, Secret},
    Manager, PeerVerdict, ProviderId, TunnelStatus,
};
use artemis_settings::GlobalSettings;
use artemis_ui::{Capabilities, Effect, Label, MeshStatus};
use std::{
    net::Ipv4Addr,
    path::{Path, PathBuf},
    sync::{mpsc, Arc, Mutex},
    thread::{Builder, JoinHandle},
    time::Duration,
};

// A selection hands off only one provider's settings. The SDK factory takes
// them once, then the worker clears any unconsumed key, even on failed login.
type Inputs = (Option<WireGuardSettings>, Option<NetBirdSettings>);
type Slot = Arc<Mutex<Inputs>>;

#[cfg(all(
    target_os = "horizon",
    target_arch = "aarch64",
    feature = "switch-remote",
    not(test)
))]
mod native {
    use super::*;
    use artemis_remote::adapters::{native_netbird, native_wireguard};

    pub fn manager(slot: Slot) -> Manager {
        let wg = slot.clone();
        Manager::new(vec![
            native_wireguard(move || wg.lock().unwrap().0.take()),
            native_netbird(move || slot.lock().unwrap().1.take()),
        ])
        .expect("unique built-in provider IDs")
    }

    // Patched lib/netbird/nb_ice.inc. No pointers or callbacks cross this ABI.
    extern "C" {
        fn netbird_set_direct_udp(enabled: bool);
        fn netbird_direct_path() -> std::ffi::c_int;
        fn netbird_direct_rtt() -> std::ffi::c_int;
    }

    pub fn direct(enabled: bool) {
        // SAFETY: the lifecycle worker holds a successful NetBird session's
        // exclusive SDK permit. Reset the global flag before releasing it.
        unsafe { netbird_set_direct_udp(enabled) }
    }

    pub fn ice() -> (bool, Option<u32>) {
        // SAFETY: both getters read atomic ints during a live session.
        unsafe {
            let direct = netbird_direct_path() != 0;
            let rtt = netbird_direct_rtt();
            (direct, (direct && rtt > 0).then_some(rtt as u32))
        }
    }
}

#[cfg(not(all(
    target_os = "horizon",
    target_arch = "aarch64",
    feature = "switch-remote",
    not(test)
)))]
mod native {
    use super::*;
    pub fn manager(_: Slot) -> Manager {
        Manager::new(vec![]).unwrap()
    }
    pub fn direct(_: bool) {}
    pub fn ice() -> (bool, Option<u32>) {
        (false, None)
    }
}

#[derive(Default)]
struct Snapshot {
    generation: u64,
    pending: bool,
    closed: bool,
    dirty: bool,
    status: MeshStatus,
    candidates: Vec<DiscoveryCandidate>,
}
type Shared = Arc<Mutex<Snapshot>>;

enum Command {
    Select(u64, ProviderId, Inputs, bool),
    Link(bool),
    Stop,
}

pub struct Mesh {
    home: PathBuf,
    manager: Manager,
    slot: Slot,
    snapshot: Shared,
    caps: Capabilities,
    worker: Option<(mpsc::Sender<Command>, JoinHandle<()>)>,
    prefer_lan: bool,
}

impl Mesh {
    #[cfg(test)]
    pub(crate) fn fake(manager: Manager) -> Self {
        Self::new(Path::new(""), manager, Slot::default())
    }

    pub(crate) fn open(home: &Path, settings: &GlobalSettings) -> Self {
        let slot = Slot::default();
        let mut mesh = Self::new(home, native::manager(slot.clone()), slot);
        mesh.prefer_lan = settings.remote_access_prefer_lan;
        if settings.remote_access_auto_connect && settings.remote_access_provider != 0 {
            // Auto-connect failure belongs on the status page. Loading the
            // host library must remain possible even if no SDK is available.
            let _ = mesh.effect(settings, &Effect::Connect(settings.remote_access_provider));
        }
        mesh
    }

    fn new(home: &Path, manager: Manager, slot: Slot) -> Self {
        let caps = Capabilities {
            wireguard: manager.available(ProviderId::WireGuard).then_some(true),
            netbird: manager.available(ProviderId::NetBird),
            ..Default::default()
        };
        let snapshot = Shared::default();
        snapshot.lock().unwrap().status.default_wireguard_path =
            wireguard_path(home, Path::new(""))
                .to_string_lossy()
                .into_owned();
        Self {
            home: home.to_owned(),
            manager,
            slot,
            snapshot,
            caps,
            worker: None,
            prefer_lan: true,
        }
    }

    pub fn capabilities(&self) -> Capabilities {
        self.caps
    }

    pub fn pending(&self) -> bool {
        self.snapshot.lock().unwrap().pending
    }
    #[cfg(test)]
    pub(crate) fn set_pending_for_test(&self, pending: bool) {
        self.snapshot.lock().unwrap().pending = pending;
    }
    pub fn status(&self) -> MeshStatus {
        self.snapshot.lock().unwrap().status.clone()
    }

    /// Nonblocking. True requests a redraw, including peer and ICE updates.
    pub fn poll(&self) -> bool {
        std::mem::take(&mut self.snapshot.lock().unwrap().dirty)
    }

    pub(crate) fn wireguard_running(&self) -> bool {
        let state = self.snapshot.lock().unwrap();
        !state.pending && state.status.active_provider == Some(ProviderId::WireGuard as i32)
    }

    pub fn routes(&self) -> Routes {
        Routes {
            manager: self.manager.clone(),
            snapshot: self.snapshot.clone(),
            generation: self.snapshot.lock().unwrap().generation,
            prefer_lan: self.prefer_lan,
        }
    }

    pub(crate) fn prefer_lan(&mut self, prefer: bool) {
        self.prefer_lan = prefer;
    }

    pub fn link_changed(&self, online: bool) {
        if let Some((tx, _)) = &self.worker {
            let _ = tx.send(Command::Link(online));
        }
    }

    fn dispatch(&mut self, command: Command) -> Result<()> {
        if self.worker.is_none() {
            let manager = self.manager.clone();
            let snapshot = self.snapshot.clone();
            let slot = self.slot.clone();
            let (tx, rx) = mpsc::channel();
            let worker = Builder::new()
                .name("mesh".into())
                .stack_size(2 * 1024 * 1024)
                .spawn(move || run(manager, slot, snapshot, rx))?;
            self.worker = Some((tx, worker));
        }
        self.worker
            .as_ref()
            .unwrap()
            .0
            .send(command)
            .map_err(|_| "VPN worker stopped".into())
    }

    /// Called after the settings transaction has committed.
    pub(crate) fn effect(&mut self, g: &GlobalSettings, effect: &Effect) -> Result<()> {
        self.prefer_lan = g.remote_access_prefer_lan;
        let requested = match effect {
            Effect::Disconnect | Effect::Connect(0) => 0,
            Effect::Connect(id) => *id,
            Effect::ReconnectNetBird => ProviderId::NetBird as i32,
            _ => return Ok(()),
        };
        let id = ProviderId::from_stored(requested);
        if requested != 0 && (requested != g.remote_access_provider || id == ProviderId::Off) {
            return Err("VPN selection changed".into());
        }
        let generation = {
            let mut state = self.snapshot.lock().unwrap();
            if state.closed {
                return Err("VPN worker stopped".into());
            }
            state.generation += 1;
            state.pending = true;
            state.dirty = true;
            state.candidates.clear();
            state.status = MeshStatus {
                default_wireguard_path: state.status.default_wireguard_path.clone(),
                active_provider: (id != ProviderId::Off).then_some(requested),
                status: Some(Label::Key(if id == ProviderId::Off {
                    "settings/remote_access_disconnecting"
                } else {
                    "settings/remote_access_connecting"
                })),
                ..Default::default()
            };
            state.generation
        };
        let inputs = match id {
            ProviderId::WireGuard => (
                Some(WireGuardSettings {
                    working_dir: self.home.clone(),
                    config_path: g.wireguard_config_path.clone().into(),
                }),
                None,
            ),
            ProviderId::NetBird => (
                None,
                Some(NetBirdSettings {
                    server: g.netbird_server.trim().to_owned(),
                    setup_key: Secret::new(g.netbird_setup_key.trim().to_owned()),
                }),
            ),
            _ => (None, None),
        };
        if let Err(err) = self.dispatch(Command::Select(
            generation,
            id,
            inputs,
            g.netbird_direct_udp,
        )) {
            let mut state = self.snapshot.lock().unwrap();
            state.status.active_provider = None;
            state.status.status = None;
            state.status.last_error = Some(Label::Literal("VPN worker unavailable"));
            state.pending = false;
            return Err(err);
        }
        Ok(())
    }

    /// Call before platform socket teardown. Pending starts are skipped,
    /// an in-flight login finishes on its worker, and its pump is joined.
    pub fn shutdown(&mut self) {
        {
            let mut state = self.snapshot.lock().unwrap();
            state.closed = true;
            state.candidates.clear();
            state.status = MeshStatus::default();
        }
        if let Some((tx, worker)) = self.worker.take() {
            let _ = tx.send(Command::Stop);
            let _ = worker.join();
        }
    }
}

impl Drop for Mesh {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn reset_ice(manager: &Manager) {
    if manager.active_provider() == Some(ProviderId::NetBird) {
        native::direct(false);
    }
}

fn run(manager: Manager, slot: Slot, snapshot: Shared, rx: mpsc::Receiver<Command>) {
    let mut current = 0;
    loop {
        let command = rx.recv_timeout(Duration::from_secs(1));
        if snapshot.lock().unwrap().closed {
            break;
        }
        match command {
            Ok(Command::Select(generation, id, settings, direct)) => {
                if generation != snapshot.lock().unwrap().generation {
                    continue;
                }
                current = generation;
                reset_ice(&manager);
                *slot.lock().unwrap() = settings;
                if id == ProviderId::Off {
                    manager.disconnect(|_| {});
                } else {
                    manager.select(id, |_| {});
                }
                *slot.lock().unwrap() = Inputs::default();
                // A newer selection or shutdown can arrive while login blocks.
                // Do not start ICE for a session which is already obsolete.
                {
                    let state = snapshot.lock().unwrap();
                    if state.closed || state.generation != current {
                        continue;
                    }
                }
                if manager.active_provider() == Some(ProviderId::NetBird) {
                    native::direct(direct);
                }
            }
            Ok(Command::Link(online)) => manager.link_changed(online),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if manager.active_provider().is_none() {
                    continue;
                }
                manager.poll();
            }
            Ok(Command::Stop) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
        manager.refresh_peers();
        let (mut status, candidates) = inspect(&manager);
        let mut state = snapshot.lock().unwrap();
        if state.generation == current && !state.closed {
            status.default_wireguard_path = state.status.default_wireguard_path.clone();
            state.dirty |=
                state.pending || state.status != status || state.candidates != candidates;
            state.pending = false;
            state.status = status;
            state.candidates = candidates;
        }
    }
    reset_ice(&manager);
    manager.disconnect(|_| {});
}

fn inspect(manager: &Manager) -> (MeshStatus, Vec<DiscoveryCandidate>) {
    let active = manager.active_provider();
    let ready = manager.ready();
    let mut status = MeshStatus {
        active_provider: active.map(|id| id as i32),
        address: manager
            .local_address()
            .map(|ip| ip.to_string())
            .unwrap_or_default(),
        ..Default::default()
    };
    status.status = Some(Label::Key(match manager.status() {
        TunnelStatus::Disabled => "settings/remote_access_off",
        TunnelStatus::Stopped => "artemis/settings/wireguard_status_stopped",
        TunnelStatus::MissingProvider | TunnelStatus::Unavailable => {
            "artemis/settings/wireguard_status_unavailable"
        }
        TunnelStatus::Running if ready => "artemis/settings/remote_access_connected",
        TunnelStatus::Running | TunnelStatus::Starting => {
            "artemis/settings/remote_access_connecting"
        }
        TunnelStatus::Error(reason) => {
            // Provider errors can contain arbitrary SDK text. Never render it.
            status.last_error = Some(match reason.as_str() {
                "artemis/settings/wireguard_error_unreadable" => {
                    Label::Key("artemis/settings/wireguard_error_unreadable")
                }
                "artemis/settings/netbird_missing_server" => {
                    Label::Key("artemis/settings/netbird_missing_server")
                }
                "artemis/settings/netbird_missing_setup_key" => {
                    Label::Key("artemis/settings/netbird_missing_setup_key")
                }
                "artemis/settings/netbird_login_failed" => {
                    Label::Key("artemis/settings/netbird_login_failed")
                }
                _ => Label::Literal("Check VPN settings and network connection"),
            });
            "artemis/settings/wireguard_status_error"
        }
    }));
    let mut candidates = vec![];
    if let Some(provider) = active {
        if provider == ProviderId::NetBird {
            (status.direct_udp, status.rtt_ms) = native::ice();
        }
        for peer in manager.peers() {
            status.peers += 1;
            status.online += usize::from(peer.online);
            if !ready || peer.id.trim().is_empty() || peer.verdict() == PeerVerdict::Hidden {
                continue;
            }
            // Unknown services are candidates only. Verify serverinfo on
            // selection so browsing never displaces an existing proxy.
            for ip in &peer.addresses {
                candidates.push(DiscoveryCandidate {
                    provider_id: provider.runtime_id().into(),
                    peer_id: peer.id.clone(),
                    display_name: peer.display_name(),
                    target_address: ip.to_string(),
                    priority: 0,
                });
            }
        }
    }
    (status, candidates)
}

/// Move this into the console job before discovery or adding a host.
#[derive(Clone)]
pub struct Routes {
    manager: Manager,
    snapshot: Shared,
    generation: u64,
    prefer_lan: bool,
}
impl Routes {
    pub(crate) fn manager(&self) -> Result<&Manager> {
        let state = self.snapshot.lock().unwrap();
        if state.closed || state.pending || state.generation != self.generation {
            return Err("VPN selection changed or is still connecting".into());
        }
        Ok(&self.manager)
    }

    /// The saved setting orders new candidates. Existing host endpoint
    /// priorities always retain their explicit order.
    pub fn candidates(&self, mut lan: Vec<DiscoveryCandidate>) -> Result<Vec<DiscoveryCandidate>> {
        self.manager()?;
        let mut peers = self.snapshot.lock().unwrap().candidates.clone();
        for peer in &mut peers {
            peer.priority = if self.prefer_lan { 1 } else { -1 };
        }
        lan.extend(peers);
        self.manager()?;
        Ok(ordered_candidates(lan))
    }

    pub fn discover(
        &self,
        network: Option<(Ipv4Addr, Ipv4Addr)>,
        cancel: &Cancellation,
    ) -> Result<Vec<DiscoveryCandidate>> {
        cancel.check()?;
        let peers = self.candidates(vec![])?;
        let lan = match network {
            Some((ip, mask)) => match mdns::discover(ip, mask, Duration::from_secs(2)) {
                Ok(found) => found,
                Err(e) if peers.is_empty() => return Err(e.into()),
                Err(_) => vec![],
            },
            None if peers.is_empty() => return Err("Connect to a network to discover hosts".into()),
            None => vec![],
        };
        cancel.check()?;
        self.candidates(lan)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn startup_requires_auto_connect_and_unavailable_sdk_does_not_expose_settings() {
        let mut g = GlobalSettings {
            remote_access_provider: 2,
            netbird_setup_key: "fixture-private-value".into(),
            wireguard_enabled: true,
            ..Default::default()
        };
        let idle = Mesh::open(Path::new("fixture"), &g);
        assert!(idle.worker.is_none());
        assert!(!idle.wireguard_running());
        assert!(idle.status().default_wireguard_path.ends_with("wg0.conf"));
        g.remote_access_auto_connect = true;
        let mesh = Mesh::open(Path::new("fixture"), &g);
        let deadline = Instant::now() + Duration::from_secs(3);
        while mesh.routes().manager().is_err() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(2));
        }
        let status = mesh.status();
        assert_eq!(status.active_provider, None);
        assert_eq!(
            status.status,
            Some(Label::Key("artemis/settings/wireguard_status_unavailable"))
        );
        assert!(!format!("{status:?}").contains(&g.netbird_setup_key));
        assert!(mesh.slot.lock().unwrap().1.is_none());
        assert!(!mesh.capabilities().netbird);
    }
}
