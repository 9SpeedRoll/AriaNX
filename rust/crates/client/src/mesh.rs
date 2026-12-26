//! Remote access runtime for the host browser. Only the lifecycle worker
//! starts or stops SDKs. Browser jobs own generation-bound route handles.
use crate::{control::Result, pair::Cancellation};
use artemis_discovery::{mdns, ordered_candidates, DiscoveryCandidate};
use artemis_remote::{
    adapters::{NetBirdSettings, WireGuardSettings},
    config::{auth_key_paths, wireguard_path, Secret},
    Manager, PeerVerdict, Provider, ProviderId, TunnelStatus,
};
use artemis_settings::GlobalSettings;
use artemis_ui::{Capabilities, Effect, Label, MeshStatus};
#[cfg(feature = "switch-tailscale")]
#[path = "tailscale_status.rs"]
mod tailscale_status;
use std::{
    net::Ipv4Addr,
    path::{Path, PathBuf},
    sync::{mpsc, Arc, Mutex},
    thread::{Builder, JoinHandle},
    time::Duration,
};

// A selection hands off only one provider's settings. The SDK factory takes
// them once, then the worker clears any unconsumed key, even on failed login.
#[derive(Default)]
struct Inputs {
    wireguard: Option<WireGuardSettings>,
    netbird: Option<NetBirdSettings>,
    #[cfg(feature = "switch-tailscale")]
    tailscale: Option<(artemis_tsnx::Config, artemis_tsnx::Launch)>,
}
type Slot = Arc<Mutex<Inputs>>;

fn registry(slot: Slot) -> Manager {
    let providers = native::providers(slot.clone());
    #[cfg(feature = "switch-tailscale")]
    let providers = {
        let mut all = providers;
        all.push(Box::new(artemis_tsnx::RustProvider::from_launch(
            move || slot.lock().unwrap().tailscale.take(),
        )));
        all
    };
    Manager::new(providers).expect("unique built-in provider IDs")
}

#[cfg(all(
    target_os = "horizon",
    target_arch = "aarch64",
    feature = "switch-remote",
    not(test)
))]
mod native {
    use super::*;
    use artemis_remote::adapters::{native_netbird, native_wireguard};

    pub fn providers(slot: Slot) -> Vec<Box<dyn Provider>> {
        let wg = slot.clone();
        vec![
            native_wireguard(move || wg.lock().unwrap().wireguard.take()),
            native_netbird(move || slot.lock().unwrap().netbird.take()),
        ]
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
    pub fn providers(_: Slot) -> Vec<Box<dyn Provider>> {
        vec![]
    }
    pub fn direct(_: bool) {}
    pub fn ice() -> (bool, Option<u32>) {
        (false, None)
    }
}

#[derive(Default)]
struct Snapshot {
    #[cfg(feature = "switch-tailscale")]
    monitor: Option<artemis_tsnx::Monitor>,
    generation: u64,
    pending: bool,
    waiting_for_routes: bool,
    closed: bool,
    dirty: bool,
    status: MeshStatus,
    candidates: Vec<DiscoveryCandidate>,
}
type Shared = Arc<Mutex<Snapshot>>;

enum Command {
    Select(u64, ProviderId, Box<Inputs>, bool),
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
        let mut mesh = Self::new(home, registry(slot.clone()), slot);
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
            tailscale: manager.available(ProviderId::Tailscale),
            ..Default::default()
        };
        let snapshot = Shared::default();
        {
            let status = &mut snapshot.lock().unwrap().status;
            status.default_wireguard_path = wireguard_path(home, Path::new(""))
                .to_string_lossy()
                .into_owned();
            status.default_tailscale_path = auth_key_paths(home, Path::new(""))[0]
                .to_string_lossy()
                .into_owned();
        }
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
        let state = self.snapshot.lock().unwrap();
        state.pending || state.waiting_for_routes
    }
    #[cfg(test)]
    pub(crate) fn set_pending_for_test(&self, pending: bool) {
        self.snapshot.lock().unwrap().pending = pending;
    }
    #[cfg(feature = "switch-tailscale")]
    pub(crate) fn tailscale_monitor(&self) -> Option<artemis_tsnx::Monitor> {
        let s = self.snapshot.lock().unwrap();
        if s.status.active_provider == Some(ProviderId::Tailscale as i32) {
            s.monitor.clone()
        } else {
            None
        }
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
        self.select(
            g,
            effect,
            #[cfg(feature = "switch-tailscale")]
            Default::default(),
        )
    }

    #[cfg(feature = "switch-tailscale")]
    pub fn connect_tailscale(
        &mut self,
        g: &GlobalSettings,
        launch: artemis_tsnx::Launch,
    ) -> Result<()> {
        self.select(g, &Effect::Connect(ProviderId::Tailscale as i32), launch)
    }

    fn select(
        &mut self,
        g: &GlobalSettings,
        effect: &Effect,
        #[cfg(feature = "switch-tailscale")] launch: artemis_tsnx::Launch,
    ) -> Result<()> {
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
            state.waiting_for_routes = false;
            state.dirty = true;
            state.candidates.clear();
            state.status = MeshStatus {
                default_wireguard_path: state.status.default_wireguard_path.clone(),
                default_tailscale_path: state.status.default_tailscale_path.clone(),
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
        let mut inputs = Inputs::default();
        match id {
            ProviderId::WireGuard => {
                inputs.wireguard = Some(WireGuardSettings {
                    working_dir: self.home.clone(),
                    config_path: g.wireguard_config_path.clone().into(),
                });
            }
            ProviderId::NetBird => {
                inputs.netbird = Some(NetBirdSettings {
                    server: g.netbird_server.trim().to_owned(),
                    setup_key: Secret::new(g.netbird_setup_key.trim().to_owned()),
                });
            }
            #[cfg(feature = "switch-tailscale")]
            ProviderId::Tailscale => {
                let config = artemis_tsnx::Config {
                    root: self.home.clone(),
                    host: g.tailscale_control_host.trim().to_owned(),
                    port: u16::try_from(g.tailscale_control_port).unwrap_or(0),
                    hostname: g.tailscale_hostname.trim().to_owned(),
                    // Preserve the distinction between omitted and malformed pins.
                    control_key: g.tailscale_control_public_key.clone(),
                    auth_file: Some(g.tailscale_auth_key_path.trim().into()),
                };
                inputs.tailscale = Some((config, launch));
            }
            _ => {}
        }
        if let Err(err) = self.dispatch(Command::Select(
            generation,
            id,
            Box::new(inputs),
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
    #[cfg(feature = "switch-tailscale")]
    let mut monitor = None;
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
                #[cfg(feature = "switch-tailscale")]
                {
                    monitor = settings
                        .tailscale
                        .as_ref()
                        .map(|(_, launch)| launch.monitor());
                    snapshot.lock().unwrap().monitor = monitor.clone();
                }
                *slot.lock().unwrap() = *settings;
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
            Ok(Command::Link(online)) => {
                if manager.active_provider().is_none() {
                    continue;
                }
                manager.link_changed(online);
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if manager.active_provider().is_none() {
                    continue;
                }
                manager.poll();
            }
            Ok(Command::Stop) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
        let (mut status, candidates, waiting_for_routes) = refresh(&manager);
        #[cfg(feature = "switch-tailscale")]
        if let Some(monitor) = &monitor {
            tailscale_status::apply(&mut status, monitor.read(), waiting_for_routes);
        }
        let mut state = snapshot.lock().unwrap();
        if state.generation == current && !state.closed {
            status.default_wireguard_path = state.status.default_wireguard_path.clone();
            status.default_tailscale_path = state.status.default_tailscale_path.clone();
            state.dirty |=
                state.pending || state.status != status || state.candidates != candidates;
            state.pending = false;
            state.waiting_for_routes = waiting_for_routes;
            state.status = status;
            state.candidates = candidates;
        }
    }
    reset_ice(&manager);
    manager.disconnect(|_| {});
}

// Called only by the lifecycle worker, serialized with selection and shutdown.
fn refresh(manager: &Manager) -> (MeshStatus, Vec<DiscoveryCandidate>, bool) {
    let active = manager.active_provider();
    if active == Some(ProviderId::Tailscale) && !manager.available(ProviderId::Tailscale) {
        // A terminal failure after startup must also invalidate leases and
        // release the worker. Preserve the selected provider for a retry.
        manager.disconnect(|_| {});
        return (
            MeshStatus {
                status: Some(Label::Key("artemis/settings/wireguard_status_error")),
                last_error: Some(Label::Literal("Check Tailscale registration and reconnect")),
                ..Default::default()
            },
            vec![],
            false,
        );
    }
    manager.refresh_peers();
    let ready = manager.routes_authoritative();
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
                #[cfg(feature = "switch-tailscale")]
                _ if manager.selection().provider == ProviderId::Tailscale => {
                    tailscale_status::startup_error(&reason)
                }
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
    (status, candidates, active.is_some() && !ready)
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
    /// The selected VPN is still coming up, so it cannot yet say which
    /// addresses it owns.
    pub(crate) fn starting(&self) -> bool {
        let state = self.snapshot.lock().unwrap();
        !state.closed
            && state.generation == self.generation
            && (state.pending || state.waiting_for_routes)
    }

    pub(crate) fn manager(&self) -> Result<&Manager> {
        let state = self.snapshot.lock().unwrap();
        if state.closed || state.pending || state.generation != self.generation {
            return Err("VPN selection changed or is still connecting".into());
        }
        Ok(&self.manager)
    }

    pub(crate) fn exit_manager(&self) -> Result<&Manager> {
        let state = self.snapshot.try_lock().map_err(|_| "VPN routes busy")?;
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
        #[cfg(feature = "switch-usb-probe")]
        lan.extend(crate::usb::candidate());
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
            Some((ip, mask)) => {
                match mdns::discover_cancellable(ip, mask, Duration::from_secs(2), || {
                    cancel.cancelled()
                }) {
                    Ok(found) => found,
                    Err(e) if peers.is_empty() => return Err(e.into()),
                    Err(_) => vec![],
                }
            }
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
    use artemis_remote::{ports::Mapping, Peer, Routes as PeerRoutes, Target};
    use std::time::Instant;

    #[test]
    fn exit_rejects_busy_and_replaced_selections() {
        let mesh = Mesh::fake(Manager::new(vec![]).unwrap());
        let routes = mesh.routes();
        assert!(routes.exit_manager().is_ok());
        let mut state = mesh.snapshot.lock().unwrap();
        assert!(routes.exit_manager().is_err());
        state.generation += 1;
        drop(state);
        assert!(routes.exit_manager().is_err());
    }

    #[test]
    fn terminal_worker_failure_retires_manager_and_allows_retry() {
        struct Failing {
            failed: bool,
            peer: Peer,
        }
        impl Provider for Failing {
            fn id(&self) -> ProviderId {
                ProviderId::Tailscale
            }
            fn available(&self) -> bool {
                !self.failed
            }
            fn start(&mut self) -> std::result::Result<(), String> {
                Ok(())
            }
            fn stop(&mut self) {
                self.failed = false;
            }
            fn poll(&mut self) {
                self.failed = true;
            }
            fn routes(&self) -> PeerRoutes<'_> {
                PeerRoutes::Tailscale(std::slice::from_ref(&self.peer))
            }
            fn activate(&mut self, _: &Target, _: [Mapping; 3]) -> std::result::Result<(), String> {
                Ok(())
            }
            fn prepare(&mut self, _: &Target, _: [Mapping; 6]) -> std::result::Result<(), String> {
                Ok(())
            }
            fn ensure_port(&mut self, _: &Target, _: Mapping) -> std::result::Result<(), String> {
                Ok(())
            }
            fn deactivate(&mut self, _: &Target) {}
        }
        let manager = Manager::new(vec![Box::new(Failing {
            failed: false,
            peer: Peer {
                id: "pc".into(),
                addresses: vec![Ipv4Addr::LOCALHOST],
                online: true,
                ..Default::default()
            },
        })])
        .unwrap();
        let id = ProviderId::Tailscale;
        assert_eq!(manager.select(id, |_| {}), TunnelStatus::Running);
        let lease = manager.acquire_peer(id, "pc", "127.0.0.1").unwrap();
        manager.poll();
        let (status, peers, waiting) = refresh(&manager);
        assert!(!waiting);
        assert_eq!(manager.status(), TunnelStatus::Stopped);
        assert_eq!(manager.active_provider(), None);
        assert_eq!(manager.selection().provider, id);
        assert!(!manager.has_route() && !lease.is_active());
        assert!(status.last_error.is_some() && status.active_provider.is_none());
        assert!(peers.is_empty());
        assert_eq!(manager.select(id, |_| {}), TunnelStatus::Running);
        assert!(!lease.is_active());
    }

    #[test]
    fn tailscale_capability_and_selection_are_gated() {
        let config = GlobalSettings {
            remote_access_provider: ProviderId::Tailscale as i32,
            ..Default::default()
        };
        let home =
            std::env::temp_dir().join(format!("artemis-missing-tsnx-{}", std::process::id()));
        assert!(!home.exists());
        let mut mesh = Mesh::open(&home, &config);
        assert_eq!(
            mesh.capabilities().tailscale,
            cfg!(feature = "switch-tailscale")
        );
        assert!(mesh.worker.is_none());
        mesh.effect(&config, &Effect::Connect(config.remote_access_provider))
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        while mesh.routes().manager().is_err() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(mesh.status().active_provider.is_none());
        assert!(Path::new(&mesh.status().default_tailscale_path).ends_with("tailscale/auth.key"));
        assert!(!home.exists());
        #[cfg(feature = "switch-tailscale")]
        {
            assert!(matches!(mesh.manager.status(), TunnelStatus::Error(_)));
            assert!(mesh.slot.lock().unwrap().tailscale.is_none());
        }
        #[cfg(not(feature = "switch-tailscale"))]
        assert_eq!(mesh.manager.status(), TunnelStatus::MissingProvider);
    }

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
        assert!(mesh.slot.lock().unwrap().netbird.is_none());
        assert!(!mesh.capabilities().netbird);
    }
}
