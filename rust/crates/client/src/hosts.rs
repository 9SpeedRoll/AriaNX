//! File-backed host operations shared by platform front ends.
//! Run connection and PIN exchange methods off the application thread.
use crate::address::Address;
use crate::control::{Connected, Endpoint, Interruptible, Result};
use crate::credentials;
use crate::desktop::Desktop;
use crate::mesh::{Mesh, Routes};
use crate::pair::Cancellation;
use artemis_discovery::{
    wol::{self, normalize_mac_address, Broadcast, WakeOnLanOverride},
    DiscoveryCandidate,
};
use artemis_host::App;
use artemis_library::{Host, HostEndpoint, HostLibrary};
use artemis_remote::ProviderId;
use artemis_settings::{ProfileStore, Settings};
use artemis_ui::Effect;
use std::net::IpAddr;
use std::path::{Path, PathBuf};

mod add;
mod availability;
pub(crate) use add::{AddInput, AddOutcome, Addition, Forgotten, Recovered};
mod reassociate;
pub(crate) use reassociate::{RouteReview, VerifiedRoute};

pub struct Library {
    home: PathBuf,
    pub settings: Settings,
    pub hosts: HostLibrary,
    pub profiles: ProfileStore,
    pub mesh: Mesh,
}

// Compare the literal SD path. Path equality also accepts aliases such as
// repeated separators and "." components.
#[cfg(any(test, target_os = "horizon"))]
fn switch_home(home: &Path) -> bool {
    #[cfg(feature = "switch-usb-probe")]
    if home.as_os_str() == crate::usb::TEST_HOME {
        return true;
    }
    home.to_str().and_then(|s| s.strip_prefix("sdmc:/switch/")) == Some(artemis_migration::CURRENT)
}

fn check_bindings(hosts: &HostLibrary, host: &Host) -> Result<()> {
    // HostLibrary merges endpoint extras by address. Prevent an unauthenticated
    // lookup from replacing a stored peer ID or converting a LAN target.
    for (i, endpoint) in host.endpoints.iter().enumerate() {
        let expected = binding(endpoint)?;
        let address: Address = endpoint.address.parse()?;
        let saved = hosts.list().iter().flat_map(|h| &h.endpoints);
        for old in saved.chain(&host.endpoints[..i]) {
            if old.address.parse::<Address>().is_ok_and(|a| {
                // A provider owns the host, including nonstandard HTTP ports.
                wake_key(a.host()) == wake_key(address.host())
            }) && binding(old)? != expected
            {
                return Err("Host address already belongs to a different route".into());
            }
        }
    }
    Ok(())
}

impl Library {
    pub fn open(home: impl AsRef<Path>) -> Result<Self> {
        Self::open_with_name(home.as_ref(), crate::pair::default_pairing_name)
    }

    fn open_with_name(
        home: &Path,
        default_name: impl FnOnce(&Path) -> Result<String>,
    ) -> Result<Self> {
        let home = home.to_owned();
        // This loader can recover credentials or publish default profiles.
        // A legacy directory is only ever a source for the read-only importer.
        #[cfg(target_os = "horizon")]
        if !switch_home(&home) {
            return Err("Invalid Rust configuration folder".into());
        }
        if home
            .file_name()
            .and_then(|s| s.to_str())
            .is_some_and(|name| {
                artemis_host_ui::IdentitySource::ALL
                    .iter()
                    .any(|source| name.eq_ignore_ascii_case(source.directory()))
            })
        {
            return Err("Open AriaNX and import legacy settings explicitly".into());
        }
        let mut settings = Settings::load(&home)?;
        if settings.global.pairing_name.is_empty() {
            // A missing display name must never lock users out of saved hosts.
            // Pairing can use its identity fallback and startup retries next time.
            settings.global.pairing_name = default_name(&home).unwrap_or_default();
        }
        // The legacy flag describes a running session, never consent to start.
        settings.global.wireguard_enabled = false;
        let hosts = HostLibrary::from_settings(&settings)?;
        // A blocked pin install must not prevent use of unrelated hosts.
        // Recovery never consumes an uninstalled pin on error.
        for host in hosts.list() {
            let _ = reassociate::recover(&home.join("key").join(host.credential_id()), host);
        }
        // Keep first-run presets in memory. Creating profile.json here would
        // mask a subsequent explicit profile import into an empty installation.
        let profiles = if home.ends_with(artemis_migration::CURRENT)
            && artemis_settings::open_saved(&home.join("settings.json"))?.is_none()
            && artemis_settings::open_saved(&home.join("profile.json"))?.is_none()
            && artemis_settings::open_saved(&home.join("artemis_profiles.json"))?.is_none()
        {
            let mut defaults = ProfileStore::default();
            defaults.add_missing_defaults();
            defaults
        } else {
            let mut saved = ProfileStore::load(&home)?;
            saved.offer_network_presets();
            saved
        };
        #[cfg(target_os = "horizon")]
        let profiles = {
            let mut profiles = profiles;
            profiles.restore_switch_presets();
            profiles
        };
        let mesh = Mesh::open(&home, &settings.global);
        Ok(Self {
            home,
            settings,
            hosts,
            profiles,
            mesh,
        })
    }

    /// Pass effects after the preferences transaction saves its draft.
    pub fn mesh_effect(&mut self, effect: &Effect) -> Result<()> {
        self.mesh.effect(&self.settings.global, effect)
    }

    pub fn poll_mesh(&mut self) -> Result<bool> {
        self.mesh
            .prefer_lan(self.settings.global.remote_access_prefer_lan);
        let changed = self.mesh.poll();
        let enabled = self.mesh.wireguard_running();
        if self.settings.global.wireguard_enabled != enabled {
            let mut next = self.settings.clone();
            next.global.wireguard_enabled = enabled;
            next.save(&self.home)?;
            self.settings = next;
        }
        Ok(changed)
    }

    fn commit_hosts(&mut self, hosts: HostLibrary) -> Result<()> {
        let mut next = self.settings.clone();
        hosts.write_to(&mut next)?;
        next.save(&self.home)?;
        self.settings = next;
        self.hosts = hosts;
        Ok(())
    }

    pub fn remember(&mut self, mut host: Host) -> Result<usize> {
        host.ensure_endpoints();
        check_bindings(&self.hosts, &host)?;
        let mut hosts = self.hosts.clone();
        let index = hosts
            .upsert(host)
            .ok_or("Invalid or conflicting host address or identity")?;
        self.commit_hosts(hosts)?;
        Ok(index)
    }

    pub fn home(&self) -> &Path {
        &self.home
    }

    pub(crate) fn change_endpoint(
        &mut self,
        index: usize,
        i: usize,
        action: artemis_host_ui::EndpointAction,
        value: &str,
    ) -> Result<()> {
        self.commit_endpoint(index, i, action, value, None)
    }

    fn commit_endpoint(
        &mut self,
        index: usize,
        i: usize,
        action: artemis_host_ui::EndpointAction,
        value: &str,
        verified: Option<&artemis_remote::Target>,
    ) -> Result<()> {
        use artemis_host_ui::EndpointAction::*;
        let mut host = self.target(index)?.host;
        let key = host.profile_key("").to_owned();
        let endpoints = &mut host.endpoints;
        endpoints.sort_by_key(|e| e.priority);
        let value = value.trim();
        if i >= endpoints.len() || value.chars().any(char::is_control) {
            return Err("Invalid address selection".into());
        }
        match action {
            Add | Edit => {
                if action == Edit && artemis_discovery::usb_hint(&endpoints[i].address) {
                    return Err("Aria Link sets this address. Reconnect it to update.".into());
                }
                let address: Address = value.parse()?;
                for (j, e) in endpoints.iter().enumerate() {
                    if action == Edit && i == j {
                        continue;
                    }
                    let old: Address = e.address.parse()?;
                    if wake_key(old.host()) == wake_key(address.host())
                        && old.http_port() == address.http_port()
                    {
                        return Err("Duplicate address".into());
                    }
                }
                // Validate just the new destination. Other legacy routes may
                // still need verification and must stay blocked independently.
                let mut candidate = Host::default();
                let route = self.mesh.routes().manual(address.clone())?;
                if identity(&route.provider_id, &route.peer_id)?
                    != verified.map(|v| (v.provider, v.peer_id.as_str()))
                {
                    return Err("VPN route changed. Add the address again.".into());
                }
                let mut new = HostEndpoint {
                    address: address.to_string(),
                    ..Default::default()
                };
                if let Some(peer) = verified {
                    new.extra
                        .insert("provider_id".into(), peer.provider.runtime_id().into());
                    new.extra
                        .insert("peer_id".into(), peer.peer_id.clone().into());
                }
                candidate.endpoints.push(new.clone());
                check_bindings(&self.hosts, &candidate)?;
                if action == Add {
                    endpoints.push(new);
                } else {
                    if binding(&endpoints[i])?.is_some() {
                        return Err(
                            "Add and verify a new VPN address before removing this one".into()
                        );
                    }
                    endpoints[i].address = new.address;
                    endpoints[i].extra.extend(new.extra);
                }
            }
            Label => endpoints[i].label = value.into(),
            Up if i > 0 => endpoints.swap(i, i - 1),
            Down if i + 1 < endpoints.len() => endpoints.swap(i, i + 1),
            Remove if endpoints.len() > 1 => {
                endpoints.remove(i);
            }
            _ => return Err("Keep at least one address".into()),
        }
        for (priority, e) in endpoints.iter_mut().enumerate() {
            e.priority = priority as i32;
        }
        host.ensure_endpoints();
        if key != host.profile_key("") {
            host.extra
                .insert("artemis_profile_address".into(), key.into());
        }
        let mut next = self.settings.clone();
        self.hosts.write_to(&mut next)?;
        next.hosts[index] = serde_json::to_value(host)?;
        self.commit_hosts(HostLibrary::from_settings(&next)?)
    }

    pub fn rename(&mut self, index: usize, name: &str) -> Result<()> {
        let name = name.trim();
        if name.is_empty() || name.chars().any(char::is_control) {
            return Err("Invalid host name".into());
        }
        let mut next = self.settings.clone();
        // Serialized rows carry the stable credential ID even for legacy hosts.
        // Editing this row never goes through untrusted discovery merge logic.
        self.hosts.write_to(&mut next)?;
        let row = next.hosts.get_mut(index).ok_or("Unknown host")?;
        row["hostname"] = name.into();
        self.commit_hosts(HostLibrary::from_settings(&next)?)
    }

    pub fn move_host(&mut self, from: usize, to: usize) -> Result<()> {
        let mut next = self.hosts.clone();
        if !next.move_host(from, to) {
            return Err("Invalid host position".into());
        }
        self.commit_hosts(next)
    }

    /// Forget the saved row and favorites. Keep pins and profile data intact.
    pub fn forget(&mut self, index: usize) -> Result<()> {
        let host = self.hosts.list().get(index).ok_or("Unknown host")?;
        let mut next = self.hosts.clone();
        if !next.remove(host) {
            return Err("Unknown host".into());
        }
        self.commit_hosts(next)
    }

    pub fn rename_profile(&mut self, id: &str, name: &str) -> Result<()> {
        let mut next = self.profiles.clone();
        if name.chars().any(char::is_control) || !next.rename(id, name.trim()) {
            return Err("Invalid profile name or ID".into());
        }
        next.save(&self.home)?;
        self.profiles = next;
        Ok(())
    }

    pub fn delete_profile(&mut self, id: &str) -> Result<()> {
        let mut next = self.profiles.clone();
        if !next.remove(id) {
            return Err("Unknown profile".into());
        }
        next.save(&self.home)?;
        self.profiles = next;
        Ok(())
    }

    pub fn favorite(&mut self, index: usize, app: &App, on: bool) -> Result<()> {
        let host = self.hosts.list().get(index).ok_or("Unknown host")?;
        let mut hosts = self.hosts.clone();
        if !hosts.set_favorite(host, app, on) {
            return Err("Unknown host".into());
        }
        self.commit_hosts(hosts)
    }

    pub fn select_profile(&mut self, index: usize, profile: Option<&str>) -> Result<()> {
        let host = self.hosts.list().get(index).ok_or("Unknown host")?;
        if profile.is_some_and(|id| self.profiles.get(id).is_none()) {
            return Err("Unknown profile".into());
        }
        let mut next = self.profiles.clone();
        next.select_for_host(host.profile_key(""), profile.unwrap_or_default());
        next.save(&self.home)?;
        self.profiles = next;
        Ok(())
    }

    fn import_paths(
        &self,
        source: artemis_host_ui::IdentitySource,
    ) -> Result<(&Path, artemis_migration::Source)> {
        use artemis_host_ui::IdentitySource;
        use artemis_migration::Source;
        let parent = self
            .home
            .parent()
            .filter(|path| self.home == path.join(artemis_migration::CURRENT))
            .ok_or("Import requires the AriaNX configuration folder")?;
        let source = match source {
            IdentitySource::Artemis => Source::Artemis,
            IdentitySource::AriaNxRust => Source::AriaNxRust,
            IdentitySource::ArtemisNx => Source::ArtemisNx,
            IdentitySource::Moonlight => Source::Moonlight,
        };
        Ok((parent, source))
    }

    pub(crate) fn import_settings(
        &mut self,
        source: artemis_host_ui::IdentitySource,
    ) -> Result<()> {
        use artemis_migration::{import_into_empty, Migration};
        let (parent, source) = self.import_paths(source)?;
        if !self.hosts.list().is_empty() {
            return Err("Rust settings already exist. No files changed.".into());
        }
        match import_into_empty(parent, source)
            .map_err(|_| "Could not import settings. Check the files and SD card.")?
        {
            Migration::AlreadyConfigured => {
                return Err("Rust settings, profiles or keys already exist.".into())
            }
            Migration::NoLegacySettings => return Err("No settings.json in this folder.".into()),
            Migration::Copied { .. } => *self = Self::open(&self.home)?,
        }
        Ok(())
    }

    /// Explicit Host options action only. Resolve the source relative to the
    /// application folder and leave trust establishment to Pair.
    pub fn import_identity(
        &self,
        index: usize,
        source: artemis_host_ui::IdentitySource,
    ) -> Result<()> {
        use artemis_migration::import_identity_for_host;
        let host = self.hosts.list().get(index).ok_or("Unknown host")?;
        let (parent, source) = self.import_paths(source)?;
        import_identity_for_host(parent, source, host).map_err(|err| match err.kind() {
            std::io::ErrorKind::AlreadyExists => {
                "Host credentials or an interrupted import already exist"
            }
            std::io::ErrorKind::NotFound => {
                "Saved host or legacy client certificate and key missing"
            }
            std::io::ErrorKind::InvalidData => {
                "Invalid settings or mismatched client certificate and key"
            }
            std::io::ErrorKind::InvalidInput => "Check the saved host and identity folders",
            _ => "Could not import identity. Check storage and file permissions.",
        })?;
        Ok(())
    }

    pub(crate) fn wake_plan(&self, index: usize, settings: WakeOnLanOverride) -> Result<WakePlan> {
        let host = self.hosts.list().get(index).ok_or("Unknown host")?;
        let mut blocked = std::collections::HashSet::new();
        // Overrides may name a different host or port. Protect explicitly
        // bound peers even when their provider is currently disconnected.
        for endpoint in self.hosts.list().iter().flat_map(|h| &h.endpoints) {
            if !matches!(binding(endpoint), Ok(None)) {
                if let Ok(address) = endpoint.address.parse::<Address>() {
                    blocked.insert(wake_key(address.host()));
                }
            }
        }
        let addresses = wake_addresses(host)?;
        if !settings.address.is_empty()
            && blocked.contains(&wake_key(settings.address.parse::<Address>()?.host()))
        {
            return Err("Wake address belongs to a saved VPN peer".into());
        }
        Ok(WakePlan {
            mac: host.mac.clone(),
            settings,
            addresses,
            blocked,
            routes: self.mesh.routes(),
        })
    }

    pub fn target(&self, index: usize) -> Result<Target> {
        let host = self.hosts.list().get(index).ok_or("Unknown host")?;
        // Neither host-controlled names nor addresses are path components.
        let dir = self.home.join("key").join(host.credential_id());
        Ok(Target {
            host: host.clone(),
            pairing_name: self.settings.global.pairing_name.clone(),
            dir,
            routes: self.mesh.routes(),
        })
    }
}

#[derive(Clone)]
pub struct Target {
    pairing_name: String,
    host: Host,
    dir: PathBuf,
    routes: Routes,
}

// Only interactive Connect can authorize a migration. Background status,
// refresh, shortcut and stream requests never propose a change of trust.
#[derive(Debug)]
pub(crate) struct ReviewNeeded(usize, artemis_remote::Target);

impl std::fmt::Display for ReviewNeeded {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Choose Connect to verify this VPN address.")
    }
}
impl std::error::Error for ReviewNeeded {}

pub struct Applications {
    pub host: Connected<Desktop>,
    pub apps: Vec<App>,
    /// Display and web-console hint. The connection separately uses a pinned
    /// contradiction to veto inferred Apollo capabilities, never to grant them.
    pub identity: Option<artemis_host::HostIdentity>,
}

/// A successful exchange does not mutate trust until the UI also accepts
/// the result for the network on which the request began.
pub(crate) struct PendingPin {
    dir: PathBuf,
    routes: Routes,
    previous: Option<Vec<u8>>,
    client: Vec<u8>,
    pin: Vec<u8>,
}

impl PendingPin {
    pub(crate) fn save(self) -> Result<()> {
        self.routes.manager()?;
        if credentials::client_certificate(&self.dir)? != self.client {
            return Err("Client identity changed".into());
        }
        credentials::install_pin_if(&self.dir, self.previous.as_deref(), &self.pin)
    }
}

impl Target {
    pub(crate) fn single_endpoint(&self, i: usize) -> Result<Self> {
        let mut target = self.clone();
        target.host.endpoints.sort_by_key(|e| e.priority);
        target.host.endpoints = vec![target
            .host
            .endpoints
            .get(i)
            .ok_or("Unknown address")?
            .clone()];
        target.host.ensure_endpoints();
        Ok(target)
    }

    pub(crate) fn pairing_address(&self) -> &str {
        self.host.preferred_address()
    }

    pub fn has_pin(&self) -> Result<bool> {
        credentials::has_pin(&self.dir)
    }

    /// Try saved addresses in priority order. A pin is mandatory for every
    /// attempt. The successful connection keeps its route lease.
    pub fn applications(&self) -> Result<Applications> {
        self.applications_cancellable(&Cancellation::default())
    }

    pub fn applications_cancellable(&self, cancel: &Cancellation) -> Result<Applications> {
        self.open_apps(cancel, false)
    }

    pub(crate) fn open_apps(
        &self,
        cancel: &Cancellation,
        interactive: bool,
    ) -> Result<Applications> {
        let authenticated = self.authenticated(cancel)?;
        let (host, apps) = self.read_apps(&authenticated, cancel, interactive)?;
        #[cfg(target_os = "horizon")]
        let mut host = host;
        #[cfg(target_os = "horizon")]
        let identity = host.identify(cancel)?;
        #[cfg(not(target_os = "horizon"))]
        let identity = None;
        Ok(Applications {
            host,
            apps,
            identity,
        })
    }

    // Keep all idempotent reads inside the same route attempt. Failed leases
    // are dropped before trying the next endpoint. Never retry launch or quit.
    #[cfg(test)]
    fn applications_with<T: crate::control::Transport + Clone>(
        &self,
        authenticated: &T,
        cancel: &Cancellation,
    ) -> Result<(Connected<T>, Vec<App>)> {
        self.read_apps(authenticated, cancel, false)
    }

    fn read_apps<T: crate::control::Transport + Clone>(
        &self,
        authenticated: &T,
        cancel: &Cancellation,
        interactive: bool,
    ) -> Result<(Connected<T>, Vec<App>)> {
        self.attempt_connect(cancel, interactive, |endpoint, inferred| {
            let host = self.connect_saved(endpoint, authenticated.clone(), inferred, cancel)?;
            let apps = host.apps_cancellable(cancel)?;
            cancel.check()?;
            Ok((host, apps))
        })
    }

    fn authenticated(&self, cancel: &Cancellation) -> Result<Desktop> {
        cancel.check()?;
        let identity = credentials::load(&self.dir)?;
        let pin = credentials::load_pin(&self.dir)?;
        Desktop::paired(identity.cert_pem(), identity.key_pem(), &pin)
    }

    pub(crate) fn connect_cancellable(&self, cancel: &Cancellation) -> Result<Connected<Desktop>> {
        let authenticated = self.authenticated(cancel)?;
        self.attempt_connect(cancel, false, |endpoint, inferred| {
            self.connect_saved(endpoint, authenticated.clone(), inferred, cancel)
        })
    }

    /// Saved private addresses that no VPN device was bound to, best first.
    fn lan_addresses(&self) -> Vec<(Address, IpAddr)> {
        let mut saved: Vec<_> = self.host.endpoints.iter().collect();
        saved.sort_by_key(|e| e.priority);
        saved
            .into_iter()
            .filter(|e| matches!(binding(e), Ok(None)))
            .filter_map(|e| {
                let address: Address = e.address.parse().ok()?;
                let ip: std::net::Ipv4Addr = address.host().parse().ok()?;
                (ip.is_private() || ip.is_link_local()).then_some((address, IpAddr::V4(ip)))
            })
            .collect()
    }

    pub(crate) fn has_lan(&self) -> bool {
        !self.lan_addresses().is_empty()
    }

    /// Dial the LAN without asking the VPN. Only callers that hold the saved
    /// certificate, or only read public status, may use this.
    fn lan_attempt<T>(
        &self,
        cancel: &Cancellation,
        mut attempt: impl FnMut(Endpoint) -> Result<T>,
    ) -> Result<Option<T>> {
        for (address, ip) in self.lan_addresses() {
            cancel.check()?;
            if let Ok(value) = attempt(self.routes.lan(address, ip)) {
                return Ok(Some(value));
            }
        }
        Ok(None)
    }

    /// A PC on the LAN must not wait for the VPN to finish starting. Away
    /// from home, wait for the VPN instead of failing while it comes up.
    fn attempt_connect<T>(
        &self,
        cancel: &Cancellation,
        interactive: bool,
        mut attempt: impl FnMut(Endpoint, bool) -> Result<T>,
    ) -> Result<T> {
        // Opening a USB session must not quietly stream over a saved LAN
        // address. The explicit USB link takes priority only while attached
        // and only for a saved, pinned host with that precise endpoint.
        #[cfg(feature = "switch-usb-probe")]
        if let Some(link) = crate::usb::active() {
            for e in &self.host.endpoints {
                if !artemis_discovery::usb_hint(&e.address) || binding(e)?.is_some() {
                    continue;
                }
                let address: Address = e.address.parse()?;
                if crate::usb::resolve(&address, Some(link)).is_ok_and(|v| v == Some(link)) {
                    cancel.check()?;
                    let mut endpoint = self
                        .routes
                        .lan(address, std::net::Ipv4Addr::LOCALHOST.into());
                    endpoint.direct_path.as_mut().unwrap().usb = Some(link);
                    return attempt(endpoint, false);
                }
            }
        }
        if self.routes.starting() && self.has_lan() {
            if let Some(value) = self.lan_attempt(cancel, |e| attempt(e, false))? {
                return Ok(value);
            }
            cancel.progress.allow_read(35);
            let started = std::time::Instant::now();
            while self.routes.starting() && started.elapsed() < std::time::Duration::from_secs(30) {
                cancel.check()?;
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        }
        self.attempt_routes(cancel, true, interactive, attempt)
    }

    // Both callers have loaded the saved client credentials and pinned TLS
    // certificate. An IP match alone never authorizes a different host.
    fn connect_saved<T: crate::control::Transport>(
        &self,
        endpoint: Endpoint,
        pinned: T,
        inferred: bool,
        cancel: &Cancellation,
    ) -> Result<Connected<T>> {
        let connected = endpoint.connect_host(pinned, cancel)?;
        if inferred {
            if let (Some(saved), Some(actual)) = (
                normalize_mac_address(&self.host.mac),
                normalize_mac_address(&connected.info().mac),
            ) {
                if saved != actual {
                    return Err("Host changed. Check the address under Addresses.".into());
                }
            }
        }
        Ok(connected)
    }

    fn route_attempts<T>(
        &self,
        cancel: &Cancellation,
        pinned: bool,
        attempt: impl FnMut(Endpoint, bool) -> Result<T>,
    ) -> Result<T> {
        self.attempt_routes(cancel, pinned, false, attempt)
    }

    fn attempt_routes<T>(
        &self,
        cancel: &Cancellation,
        pinned: bool,
        interactive: bool,
        attempt: impl FnMut(Endpoint, bool) -> Result<T>,
    ) -> Result<T> {
        #[cfg(all(target_os = "horizon", feature = "switch-media"))]
        let external = crate::nbx::tailscale_routes;
        #[cfg(not(all(target_os = "horizon", feature = "switch-media")))]
        let external = |_| false;
        self.attempt_with_sysmodule(cancel, pinned, interactive, external, attempt)
    }

    fn attempt_with_sysmodule<T>(
        &self,
        cancel: &Cancellation,
        pinned: bool,
        interactive: bool,
        external: impl Fn(std::net::Ipv4Addr) -> bool,
        mut attempt: impl FnMut(Endpoint, bool) -> Result<T>,
    ) -> Result<T> {
        let mut endpoints: Vec<_> = self.host.endpoints.iter().enumerate().collect();
        endpoints.sort_by_key(|(_, e)| e.priority);
        let mut tunnel = false;
        let mut last = None;
        for (index, saved) in endpoints {
            cancel.check()?;
            let expected = binding(saved)?;
            // LAN alternatives may precede a tunnel. After choosing a VPN,
            // only another explicitly bound tunnel may follow a failure.
            if expected.is_none() && tunnel {
                continue;
            }
            // A literal saved while using LAN or the external sysmodule can
            // belong to the built-in VPN now. Acquire the current peer lease
            // only for a pinned connection. Never rewrite a stored binding,
            // use DNS to infer one, or fall through to direct on failure.
            let owner = if interactive || (pinned && expected.is_none()) {
                let address: Address = saved.address.parse()?;
                match address.host().parse::<std::net::Ipv4Addr>() {
                    Ok(ip) => self
                        .routes
                        .manager()?
                        .route_owner(ip.into())
                        .map_err(|_| "VPN is updating. Try Connect again in a moment.")?,
                    Err(_) => None,
                }
            } else {
                None
            };
            if interactive {
                if let Some(peer) = &owner {
                    if expected != Some((peer.provider, peer.peer_id.as_str())) {
                        return Err(ReviewNeeded(index, peer.clone()).into());
                    }
                }
            }
            let route = match &owner {
                Some(peer) => identity(peer.provider.runtime_id(), &peer.peer_id)?,
                None => expected,
            };
            tunnel |= route.is_some();
            // Tailscale NX routes ordinary sockets. Keep the saved peer for
            // built-in mode and require pinned TLS on this temporary route.
            // Never retry a failed built-in lease over another transport.
            let via_nx = pinned
                && matches!(expected, Some((ProviderId::Tailscale, _)))
                && self.routes.manager()?.active_provider().is_none()
                && saved
                    .address
                    .parse::<Address>()?
                    .host()
                    .parse::<std::net::Ipv4Addr>()
                    .is_ok_and(|ip| matches!(ip.octets(), [100, 64..=127, _, _]) && external(ip));
            if last.is_some() || route.is_some() || via_nx {
                cancel.progress.allow_read(25);
            }
            let result = self.routes.attempt_endpoint(
                &saved.address,
                if via_nx { None } else { route },
                cancel,
                |endpoint| attempt(endpoint, via_nx || (owner.is_some() && expected.is_none())),
            );
            match result {
                Ok(value) => return Ok(value),
                Err(err) => {
                    tunnel |= err.is::<TunnelOwned>();
                    last = Some(err);
                }
            }
        }
        cancel.check()?;
        Err(last.unwrap_or_else(|| "No usable host address".into()))
    }

    pub fn pair(&self, pin: &str, cancel: Cancellation) -> Result<()> {
        self.stage_pair(pin, cancel, false)?.save()
    }

    /// Only call after an explicit user request to replace an existing pin.
    pub fn pair_again(&self, pin: &str, cancel: Cancellation) -> Result<()> {
        self.stage_pair(pin, cancel, true)?.save()
    }

    pub(crate) fn stage_pair(
        &self,
        pin: &str,
        cancel: Cancellation,
        renew: bool,
    ) -> Result<PendingPin> {
        self.stage_pair_with_probe(pin, cancel, renew, None)
    }

    pub(super) fn stage_pair_with_probe(
        &self,
        pin: &str,
        cancel: Cancellation,
        renew: bool,
        probe: Option<(Endpoint, artemis_host::ServerInfo)>,
    ) -> Result<PendingPin> {
        cancel.check()?;
        let previous = self
            .has_pin()?
            .then(|| credentials::load_pin(&self.dir))
            .transpose()?;
        if !renew && previous.is_some() {
            return Err("Directory already has a paired host".into());
        }
        // Probe alternatives before consuming the single-use pairing token.
        // Never replay a PIN exchange against a second endpoint.
        let (endpoint, info) = if let Some((endpoint, info)) = probe {
            self.routes.manager()?;
            if info.current_game != 0 {
                return Err("Close the running game before pairing".into());
            }
            if let (Some(a), Some(b)) = (
                normalize_mac_address(&self.host.mac),
                normalize_mac_address(&info.mac),
            ) {
                if a != b {
                    return Err("Host identity changed".into());
                }
            }
            (endpoint, Some(info))
        } else {
            (self.preflight(&Desktop::plain(), &cancel)?, None)
        };
        cancel.check()?;
        let identity = if renew {
            credentials::for_pairing(&self.dir)?
        } else {
            credentials::load_or_create(&self.dir)?
        };
        let tls = |der: &[u8]| Desktop::paired(identity.cert_pem(), identity.key_pem(), der);
        let pinned = previous.as_deref().map(tls).transpose()?;
        let peer = endpoint.pair_with_probe(
            &Desktop::plain(),
            &identity,
            pin,
            cancel,
            pinned,
            tls,
            info,
            &self.pairing_name,
        )?;
        Ok(PendingPin {
            dir: self.dir.clone(),
            routes: self.routes.clone(),
            previous,
            client: identity.cert_pem().to_vec(),
            pin: peer,
        })
    }

    fn preflight(
        &self,
        transport: &impl crate::control::Transport,
        cancel: &Cancellation,
    ) -> Result<Endpoint> {
        self.attempt_routes(cancel, false, true, |endpoint, _| {
            let info = endpoint.probe(&Interruptible(transport, cancel))?;
            if let (Some(saved), Some(actual)) = (
                normalize_mac_address(&self.host.mac),
                normalize_mac_address(&info.mac),
            ) {
                if saved != actual {
                    return Err("Host identity changed".into());
                }
            }
            if info.current_game != 0 {
                return Err("Close the running game before pairing".into());
            }
            Ok(endpoint)
        })
    }
}

pub fn lookup(address: Address) -> Result<Host> {
    lookup_cancellable(address, &Default::default())
}

pub fn lookup_cancellable(address: Address, cancel: &Cancellation) -> Result<Host> {
    probe(
        Endpoint::direct(address),
        None,
        0,
        &Desktop::plain(),
        cancel,
    )
}

type Binding<'a> = Option<(ProviderId, &'a str)>;

fn identity<'a>(provider: &str, peer: &'a str) -> Result<Binding<'a>> {
    if provider.is_empty() && peer.is_empty() {
        return Ok(None);
    }
    let id = [
        ProviderId::WireGuard,
        ProviderId::NetBird,
        ProviderId::Tailscale,
    ]
    .into_iter()
    .find(|id| id.runtime_id() == provider)
    .ok_or("Unknown VPN provider")?;
    if peer.trim().is_empty() || peer.chars().any(char::is_control) {
        return Err("VPN peer identity missing".into());
    }
    Ok(Some((id, peer)))
}

fn binding(saved: &HostEndpoint) -> Result<Binding<'_>> {
    let invalid = "Incomplete saved VPN route";
    match (saved.extra.get("provider_id"), saved.extra.get("peer_id")) {
        (None, None) => Ok(None),
        (Some(provider), Some(peer)) => {
            let id = provider.as_str().filter(|s| !s.is_empty()).ok_or(invalid)?;
            identity(id, peer.as_str().ok_or(invalid)?)
        }
        _ => Err(invalid.into()),
    }
}

fn wake_key(host: &str) -> String {
    host.parse::<IpAddr>()
        .map(|ip| ip.to_canonical().to_string())
        .unwrap_or_else(|_| host.trim_end_matches('.').to_ascii_lowercase())
}

pub(crate) struct WakePlan {
    mac: String,
    settings: WakeOnLanOverride,
    addresses: Vec<String>,
    blocked: std::collections::HashSet<String>,
    routes: Routes,
}

impl WakePlan {
    pub(crate) fn send(&self, broadcast: Broadcast, cancel: &Cancellation) -> Result<usize> {
        use std::io;
        use std::net::SocketAddr;
        cancel.check()?;
        let manager = self.routes.manager()?;
        if manager.active_provider().is_some() && !manager.routes_authoritative() {
            return Err("Waiting for VPN routes".into());
        }
        let sent = wol::wake_up_host_checked(
            &self.mac,
            &self.addresses,
            &self.settings,
            broadcast,
            |host, port| {
                let ips = artemis_transport::resolve_for_route(host, &|| cancel.cancelled())
                    .map_err(io::Error::other)?;
                Ok(ips
                    .into_iter()
                    .map(|ip| SocketAddr::new(ip, port))
                    .collect())
            },
            |target| {
                cancel.check().map_err(io::Error::other)?;
                if self
                    .blocked
                    .contains(&target.ip().to_canonical().to_string())
                {
                    return Err(io::Error::other("Wake address belongs to a saved VPN peer"));
                }
                self.routes
                    .require_direct(target.ip())
                    .map_err(io::Error::other)
            },
        )?;
        Ok(sent)
    }
}

/// Wake packets use the LAN socket. Never send a tunnel address to it.
fn wake_addresses(host: &Host) -> Result<Vec<String>> {
    let mut addresses = Vec::new();
    for saved in &host.endpoints {
        if matches!(binding(saved), Ok(None)) {
            addresses.push(saved.address.clone());
        }
    }
    if addresses.is_empty() {
        return Err("Wake-on-LAN requires a saved LAN address".into());
    }
    Ok(addresses)
}

#[derive(Debug)]
struct TunnelOwned;

impl std::fmt::Display for TunnelOwned {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Choose Connect on the saved PC to verify the VPN address.")
    }
}

impl std::error::Error for TunnelOwned {}

/// A checked DNS answer shared by HTTP, TLS and libmoonlight. Keep the
/// original name in the URL, saved address and authenticated host identity.
#[derive(Clone)]
pub(crate) struct DirectPath {
    routes: Routes,
    vpn_active: bool,
    ip: Option<IpAddr>,
    stream_host: String,
    /// Opened on the LAN while the VPN was starting. It never crosses the VPN,
    /// so the VPN's later routes and state do not apply to it.
    lan: bool,
    #[cfg(feature = "switch-usb-probe")]
    usb: Option<aria_usb_link::Link>,
}

impl DirectPath {
    #[cfg(feature = "switch-usb-probe")]
    pub(crate) fn is_usb(&self) -> bool {
        self.usb.is_some()
    }
    #[cfg(feature = "switch-usb-probe")]
    pub(crate) fn check_usb(&self, service: Option<crate::usb::Service>) -> Result<()> {
        if let Some(link) = self.usb {
            if !crate::usb::current(link, crate::usb::active())
                || service.is_some_and(|s| !s.matches(link))
            {
                return Err(
                    "USB session changed or unsupported host port. Reconnect with Aria Link."
                        .into(),
                );
            }
        }
        Ok(())
    }
    pub(crate) fn checked_ip(&self) -> Result<Option<IpAddr>> {
        #[cfg(feature = "switch-usb-probe")]
        self.check_usb(None)?;
        if self.lan {
            return Ok(self.ip);
        }
        // Changing VPN selection also invalidates sessions opened while off.
        self.routes.manager()?;
        if let Some(ip) = self.ip {
            self.routes.require_direct(ip)?;
        }
        Ok(self.ip)
    }

    /// Exit cannot start a DNS worker. libnx shutdown must join even a
    /// timed-out resolver before it can close sockets.
    pub(crate) fn exit_ip(&self) -> Result<Option<IpAddr>> {
        #[cfg(feature = "switch-usb-probe")]
        self.check_usb(None)?;
        let ip = self
            .ip
            .or_else(|| self.stream_host.parse().ok())
            .ok_or("No numeric host address available at exit")?;
        if self.lan {
            return Ok(Some(ip));
        }
        let checked = self.vpn_active.then_some(ip);
        if !self.routes.exit_manager()?.allows_direct_exit(checked) {
            return Err("Direct route unavailable at exit".into());
        }
        // A selection can be queued before the manager processes it.
        self.routes.exit_manager()?;
        Ok(Some(ip))
    }

    pub(crate) fn stream_host(&self) -> &str {
        &self.stream_host
    }
}

impl Routes {
    fn lan(&self, address: Address, ip: IpAddr) -> Endpoint {
        let mut endpoint = Endpoint::direct(address);
        endpoint.direct_path = Some(DirectPath {
            routes: self.clone(),
            vpn_active: false,
            ip: Some(ip),
            stream_host: ip.to_string(),
            lan: true,
            #[cfg(feature = "switch-usb-probe")]
            usb: None,
        });
        endpoint
    }

    fn require_direct(&self, ip: IpAddr) -> Result<()> {
        if self
            .manager()?
            .owns_ip(ip)
            .map_err(|_| "Waiting for VPN routes")?
        {
            return Err(TunnelOwned.into());
        }
        self.manager()?;
        Ok(())
    }

    fn direct<T>(
        &self,
        address: Address,
        cancel: &Cancellation,
        mut attempt: impl FnMut(Endpoint) -> Result<T>,
    ) -> Result<T> {
        cancel.check()?;
        #[cfg(feature = "switch-usb-probe")]
        if let Some(link) = crate::usb::resolve(&address, crate::usb::active())? {
            // Only resolve this one live USB identity to the local listeners.
            // Keep the alias on the Endpoint for pairing and persistence.
            let mut endpoint = self.lan(address, std::net::Ipv4Addr::LOCALHOST.into());
            endpoint.direct_path.as_mut().unwrap().usb = Some(link);
            return attempt(endpoint);
        }
        let vpn_active = self.manager()?.active_provider().is_some();
        // Switch exit must reuse the address selected by the successful
        // preflight, even for a LAN hostname with no active VPN.
        let pin_name = cfg!(target_os = "horizon") && address.host().parse::<IpAddr>().is_err();
        if !vpn_active && !pin_name {
            let mut endpoint = Endpoint::direct(address);
            endpoint.direct_path = Some(DirectPath {
                routes: self.clone(),
                vpn_active,
                ip: None,
                stream_host: endpoint.address.host().to_owned(),
                lan: false,
                #[cfg(feature = "switch-usb-probe")]
                usb: None,
            });
            return attempt(endpoint);
        }
        if vpn_active && !self.manager()?.routes_authoritative() {
            return Err("Waiting for VPN routes".into());
        }
        let answers = artemis_transport::resolve_for_route(address.host(), &|| cancel.cancelled())?;
        self.direct_with_answers(address, &answers, vpn_active, cancel, attempt)
    }

    /// Validate all answers before the first socket. Only preflight and
    /// idempotent reads use this loop. The successful Endpoint pins one answer
    /// for subsequent pairing, control requests and native streaming.
    fn direct_with_answers<T>(
        &self,
        address: Address,
        answers: &[IpAddr],
        vpn_active: bool,
        cancel: &Cancellation,
        mut attempt: impl FnMut(Endpoint) -> Result<T>,
    ) -> Result<T> {
        cancel.check()?;
        for &ip in answers {
            self.require_direct(ip)?;
        }
        let mut tried = std::collections::HashSet::new();
        let mut last = None;
        for &ip in answers {
            if !tried.insert(ip) {
                continue;
            }
            cancel.check()?;
            self.require_direct(ip)?;
            let mut endpoint = Endpoint::direct(address.clone());
            endpoint.direct_path = Some(DirectPath {
                routes: self.clone(),
                vpn_active,
                ip: Some(ip),
                stream_host: ip.to_string(),
                lan: false,
                #[cfg(feature = "switch-usb-probe")]
                usb: None,
            });
            match attempt(endpoint) {
                Ok(value) => return Ok(value),
                Err(err) if err.is::<TunnelOwned>() => return Err(err),
                Err(err) => last = Some(err),
            }
        }
        cancel.check()?;
        Err(last.unwrap_or_else(|| "No address for host".into()))
    }

    fn endpoint(
        &self,
        address: &str,
        binding: Binding<'_>,
        cancel: &Cancellation,
    ) -> Result<Endpoint> {
        self.attempt_endpoint(address, binding, cancel, Ok)
    }

    fn attempt_endpoint<T>(
        &self,
        address: &str,
        binding: Binding<'_>,
        cancel: &Cancellation,
        mut attempt: impl FnMut(Endpoint) -> Result<T>,
    ) -> Result<T> {
        cancel.check()?;
        let address: Address = address.parse()?;
        let manager = self.manager()?;
        match binding {
            Some((id, peer)) => {
                let _ = cancel.progress.acquiring.set(());
                let lease = manager
                    .acquire_peer(id, peer, &address.to_string())
                    .map_err(|_| "VPN device unavailable. Check Mesh Network and the saved IP.")?;
                self.manager()?;
                cancel.check()?;
                let _ = cancel.progress.leased.set(());
                attempt(Endpoint::from_lease(lease)?)
            }
            None => self.direct(address, cancel, attempt),
        }
    }

    /// Manual addresses may resolve to an active WireGuard AllowedIPs route.
    /// Persist that authenticated binding on the returned host.
    pub fn lookup(&self, address: Address, cancel: &Cancellation) -> Result<Host> {
        self.lookup_with(address, &Desktop::plain(), cancel)
    }

    fn lookup_with(
        &self,
        address: Address,
        transport: &impl crate::control::Transport,
        cancel: &Cancellation,
    ) -> Result<Host> {
        cancel.check()?;
        let lease = self
            .manager()?
            .acquire(&address.to_string())
            .map_err(|_| "VPN refused the host route")?;
        self.manager()?;
        let host = if let Some(lease) = lease {
            let target = lease.target().clone();
            probe(
                Endpoint::from_lease(lease)?,
                Some((target.provider, &target.peer_id)),
                0,
                transport,
                cancel,
            )?
        } else {
            self.direct(address, cancel, |endpoint| {
                probe(endpoint, None, 0, transport, cancel)
            })?
        };
        self.manager()?;
        Ok(host)
    }

    /// Run on the console worker. Pass its result to Library::remember.
    pub fn lookup_candidate(
        &self,
        candidate: &DiscoveryCandidate,
        cancel: &Cancellation,
    ) -> Result<Host> {
        self.probe_candidate(candidate, &Desktop::plain(), cancel)
    }

    /// Cheap UI validation before spawning a console job. Route acquisition
    /// on that job separately verifies the current authenticated peer.
    pub fn validate_candidate(&self, candidate: &DiscoveryCandidate) -> Result<()> {
        self.manager()?;
        identity(&candidate.provider_id, &candidate.peer_id)?;
        candidate.target_address.parse::<Address>()?;
        Ok(())
    }

    fn probe_candidate(
        &self,
        candidate: &DiscoveryCandidate,
        transport: &impl crate::control::Transport,
        cancel: &Cancellation,
    ) -> Result<Host> {
        self.probe_route(candidate, transport, cancel)
            .map(|(host, _, _)| host)
    }

    fn probe_route(
        &self,
        candidate: &DiscoveryCandidate,
        transport: &impl crate::control::Transport,
        cancel: &Cancellation,
    ) -> Result<(Host, Endpoint, artemis_host::ServerInfo)> {
        cancel.check()?;
        let expected = identity(&candidate.provider_id, &candidate.peer_id)?;
        let result =
            self.attempt_endpoint(&candidate.target_address, expected, cancel, |endpoint| {
                let started = std::time::Instant::now();
                let get =
                    || probe_route(&endpoint, expected, candidate.priority, transport, cancel);
                // Only retry a fast, failed read-only discovery GET. Keep the
                // original lease. Never replay pairing or a TLS rejection.
                let (host, info) = match get() {
                    Err(e)
                        if matches!(expected, Some((ProviderId::Tailscale, _)))
                            && started.elapsed() < std::time::Duration::from_secs(1)
                            && matches!(
                                e.downcast_ref::<artemis_transport::Error>(),
                                Some(
                                    artemis_transport::Error::Http
                                        | artemis_transport::Error::Connection
                                )
                            ) =>
                    {
                        cancel.check()?;
                        let _ = cancel.progress.retry_probe.set(());
                        get()?
                    }
                    other => other?,
                };
                Ok((host, endpoint, info))
            })?;
        self.manager()?;
        Ok(result)
    }
}

fn probe(
    endpoint: Endpoint,
    binding: Binding<'_>,
    priority: i32,
    transport: &impl crate::control::Transport,
    cancel: &Cancellation,
) -> Result<Host> {
    probe_route(&endpoint, binding, priority, transport, cancel).map(|(host, _)| host)
}

fn probe_route(
    endpoint: &Endpoint,
    binding: Binding<'_>,
    priority: i32,
    transport: &impl crate::control::Transport,
    cancel: &Cancellation,
) -> Result<(Host, artemis_host::ServerInfo)> {
    cancel.check()?;
    let info = endpoint.probe(&Interruptible(transport, cancel))?;
    cancel.check()?;
    let mut host = Host {
        hostname: info.hostname.clone(),
        mac: info.mac.clone(),
        ..Host::default()
    };
    host.add_endpoint("", &endpoint.address.to_string());
    let saved = &mut host.endpoints[0];
    saved.priority = priority;
    if let Some((id, peer)) = binding {
        saved
            .extra
            .insert("provider_id".into(), id.runtime_id().into());
        saved.extra.insert("peer_id".into(), peer.into());
    }
    Ok((host, info))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control::Transport;
    use artemis_remote::{
        ports::Mapping, Manager, Peer, Provider, Routes as Table, Target as PeerTarget,
    };
    use std::{
        cell::RefCell,
        sync::{mpsc, Arc, Mutex},
        time::{Duration, Instant},
    };

    #[test]
    fn switch_home_allows_only_fixed_enabled_folders() {
        assert!(switch_home(Path::new("sdmc:/switch/AriaNX")));
        assert_eq!(
            switch_home(Path::new("sdmc:/switch/AriaNX-USB-Test")),
            cfg!(feature = "switch-usb-probe")
        );
        for path in [
            "sdmc:/switch/AriaNX-Other",
            "sdmc:/switch/AriaNX/../AriaNX-USB-Test",
            "sdmc:/switch/AriaNX-USB-Test/.",
            "sdmc:/switch//AriaNX-USB-Test",
            "sdmc:/switch/AriaNX-USB-Test/key",
            "sdmc:/switch/arianx-usb-test",
            "/switch/AriaNX-USB-Test",
        ] {
            assert!(!switch_home(Path::new(path)), "{path}");
        }
    }

    #[test]
    fn pairing_name_failure_keeps_existing_hosts_accessible() {
        let home = std::env::temp_dir().join(format!("aria-name-failure-{}", std::process::id()));
        let fail = |_: &Path| -> Result<String> { Err("Random source unavailable".into()) };
        let mut library = Library::open_with_name(&home, fail).unwrap();
        let index = library
            .remember(Host {
                hostname: "Studio".into(),
                address: "pc.local".into(),
                ..Default::default()
            })
            .unwrap();
        let reopened = Library::open_with_name(&home, fail).unwrap();
        assert_eq!(reopened.target(index).unwrap().host.hostname, "Studio");
        assert!(reopened.settings.global.pairing_name.is_empty());
        let recovered = Library::open(&home).unwrap();
        assert!(recovered
            .settings
            .global
            .pairing_name
            .starts_with("AriaNX-"));
        assert_eq!(
            recovered.target(index).unwrap().dir,
            reopened.target(index).unwrap().dir
        );
        std::fs::remove_dir_all(home).unwrap();
    }

    #[cfg(feature = "switch-usb-probe")]
    #[test]
    fn usb_test_profile_starts_unpaired_and_preserves_the_normal_pin() {
        use std::fs;
        let root = std::env::temp_dir().join(format!("aria-usb-profile-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let normal = root.join(artemis_migration::CURRENT);
        let test = root.join(Path::new(crate::usb::TEST_HOME).file_name().unwrap());
        let host = Host {
            hostname: "Fixture".into(),
            address: "192.0.2.1".into(),
            ..Default::default()
        };
        let mut saved = Library::open(&normal).unwrap();
        let index = saved.remember(host.clone()).unwrap();
        let primary = saved.target(index).unwrap().dir;
        fs::create_dir_all(&primary).unwrap();
        credentials::save_pin(&primary, b"normal pin").unwrap();
        let settings = fs::read(normal.join("settings.json")).unwrap();

        let mut isolated = Library::open(&test).unwrap();
        assert!(isolated.hosts.list().is_empty());
        assert!(!test.join("key").exists());
        for source in artemis_host_ui::IdentitySource::ALL {
            assert!(isolated.import_paths(source).is_err());
        }
        let index = isolated.remember(host).unwrap();
        let target = isolated.target(index).unwrap();
        assert!(!target.has_pin().unwrap());
        assert_eq!(target.dir.file_name(), primary.file_name());
        assert!(target.dir.starts_with(&test));
        fs::create_dir_all(&target.dir).unwrap();
        credentials::save_pin(&target.dir, b"test pin").unwrap();
        assert_eq!(credentials::load_pin(&primary).unwrap(), b"normal pin");
        assert_eq!(fs::read(normal.join("settings.json")).unwrap(), settings);
        fs::remove_dir_all(root).unwrap();
    }

    struct Fake {
        id: ProviderId,
        peers: Vec<Peer>,
        events: Arc<Mutex<Vec<&'static str>>>,
        gate: Option<mpsc::Receiver<()>>,
    }

    impl Provider for Fake {
        fn id(&self) -> ProviderId {
            self.id
        }
        fn available(&self) -> bool {
            true
        }
        fn start(&mut self) -> std::result::Result<(), String> {
            self.events.lock().unwrap().push("start");
            if let Some(gate) = self.gate.take() {
                gate.recv_timeout(Duration::from_secs(4)).unwrap();
            }
            Ok(())
        }
        fn stop(&mut self) {
            self.events.lock().unwrap().push("stop");
        }
        fn routes(&self) -> Table<'_> {
            if self.id == ProviderId::WireGuard {
                return Table::WireGuard {
                    peer_id: "stable",
                    allowed_ips: "192.0.2.0/24",
                };
            }
            if self.id == ProviderId::Tailscale {
                return Table::Tailscale(&self.peers);
            }
            Table::NetBird(&self.peers)
        }
        fn link_changed(&mut self, online: bool) {
            if !online {
                self.peers[0].id = "replacement".into();
            }
        }
        fn exit_routes(&self) -> Option<Table<'_>> {
            Some(self.routes())
        }
        fn authorized(&self, t: &PeerTarget) -> bool {
            self.id == ProviderId::WireGuard || self.peers[0].id == t.peer_id
        }
        fn activate(&mut self, t: &PeerTarget, _: [Mapping; 3]) -> std::result::Result<(), String> {
            self.events.lock().unwrap().push("activate");
            if t.address.ends_with(":55555") {
                return Err("refused".into());
            }
            Ok(())
        }
        fn prepare(&mut self, _: &PeerTarget, _: [Mapping; 6]) -> std::result::Result<(), String> {
            Ok(())
        }
        fn ensure_port(&mut self, _: &PeerTarget, _: Mapping) -> std::result::Result<(), String> {
            Ok(())
        }
        fn deactivate(&mut self, _: &PeerTarget) {
            self.events.lock().unwrap().push("deactivate");
        }
    }

    #[derive(Default)]
    struct Probe(RefCell<Vec<String>>);
    impl Transport for Probe {
        fn send_resolved(
            &self,
            url: &str,
            request: &artemis_host::Request,
            ip: IpAddr,
            _cancel: Option<&Cancellation>,
        ) -> Result<Vec<u8>> {
            assert!(matches!(ip, IpAddr::V4(v4) if v4.is_private() || v4.is_loopback()));
            self.send(url, request)
        }

        fn send(&self, url: &str, _: &artemis_host::Request) -> Result<Vec<u8>> {
            let authority = url.split('/').nth(2).unwrap();
            self.0.borrow_mut().push(authority.to_owned());
            if authority.starts_with("offline") || authority.starts_with("10.0.0.9:") {
                return Err("unreachable".into());
            }
            Ok(include_bytes!("../../host/tests/server.xml").to_vec())
        }
    }

    pub(super) fn wait(mut done: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(3);
        while !done() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    pub(super) fn mesh(
        events: Arc<Mutex<Vec<&'static str>>>,
        gate: Option<mpsc::Receiver<()>>,
    ) -> Mesh {
        let peer = Peer {
            id: "stable".into(),
            name: "Studio".into(),
            online: true,
            addresses: vec!["192.0.2.80".parse().unwrap()],
            ..Default::default()
        };
        let manager = Manager::new(vec![Box::new(Fake {
            id: ProviderId::NetBird,
            peers: vec![peer, Peer::default()],
            events,
            gate,
        })])
        .unwrap();
        let mut mesh = Mesh::fake(manager);
        let settings = artemis_settings::GlobalSettings {
            remote_access_provider: 2,
            remote_access_prefer_lan: false,
            ..Default::default()
        };
        assert!(mesh.capabilities().netbird);
        assert!(mesh.effect(&settings, &Effect::Connect(1)).is_err());
        mesh.effect(&settings, &Effect::Connect(2)).unwrap();
        mesh
    }

    #[test]
    fn a_pc_on_the_lan_does_not_wait_for_a_starting_vpn() {
        let mesh = Mesh::fake(Manager::new(vec![]).unwrap());
        mesh.set_pending_for_test(true);
        let target = |addresses: &[&str]| Target {
            pairing_name: String::new(),
            host: Host {
                endpoints: addresses
                    .iter()
                    .enumerate()
                    .map(|(i, a)| HostEndpoint {
                        address: (*a).into(),
                        priority: i as i32,
                        ..Default::default()
                    })
                    .collect(),
                ..Default::default()
            },
            dir: PathBuf::from("unused"),
            routes: mesh.routes(),
        };
        let pc = target(&["100.64.0.2", "pc.example", "192.168.1.20"]);
        let cancel = Cancellation::default();
        // Only the private address is tried, and the session stays usable
        // while the VPN has yet to report its routes.
        let ip = pc
            .attempt_connect(&cancel, true, |endpoint, _| {
                endpoint.direct_path.as_ref().unwrap().checked_ip()
            })
            .unwrap();
        assert_eq!(ip, Some("192.168.1.20".parse().unwrap()));
        // With no LAN address there is nothing to try early.
        let away = target(&["100.64.0.2", "203.0.113.5"]);
        assert!(!away.has_lan());
        assert!(away.attempt_connect(&cancel, false, |_, _| Ok(())).is_err());
    }

    #[test]
    fn typed_addresses_keep_order_and_use_only_the_responding_target_for_pairing() {
        for invalid in ["", ",", "pc,,other", "pc,https://bad", "host:65536"] {
            assert!(AddInput::typed(invalid).is_err());
        }
        let mesh = Mesh::fake(Manager::new(vec![]).unwrap());
        let saved = HostLibrary::default();
        let probe = Probe::default();
        let add = mesh
            .routes()
            .check_add_with(
                AddInput::typed("offline, OFFLINE:47989, 10.0.0.1:52000, [::1]:45000").unwrap(),
                &saved,
                Path::new("."),
                &Cancellation::default(),
                &probe,
            )
            .unwrap();
        assert_eq!(
            add.host.connection_addresses(),
            ["offline", "10.0.0.1:52000", "[::1]:45000"]
        );
        assert_eq!(add.target.host.connection_addresses(), ["10.0.0.1:52000"]);
        assert_eq!(
            add.target.dir,
            Path::new(".").join("key").join(add.host.credential_id())
        );
        assert!(saved.list().is_empty());
        assert_eq!(*probe.0.borrow(), ["offline:47989", "10.0.0.1:52000"]);
        assert!(add.host.endpoints[2].label.is_empty());
    }

    // Public /serverinfo may mask the MAC until paired HTTPS is available.
    struct Masked;
    impl Transport for Masked {
        fn send(&self, url: &str, _: &artemis_host::Request) -> Result<Vec<u8>> {
            if url.starts_with("http://10.0.0.9:") {
                return Err("unreachable".into());
            }
            Ok(include_str!("../../host/tests/server.xml")
                .replace("00:01:02:03:04:05", "00:00:00:00:00:00")
                .into_bytes())
        }
    }

    #[test]
    fn add_alias_reuses_the_saved_row_for_manual_and_discovered_hosts() {
        let mesh = Mesh::fake(Manager::new(vec![]).unwrap());
        let routes = mesh.routes();
        for (stored, selected) in [
            ("10.0.0.1:47989", "10.0.0.1"),
            ("10.0.0.1", "10.0.0.1:47989"),
            ("Studio.local:52000", "studio.LOCAL:52000"),
            ("::1", "[0:0:0:0:0:0:0:1]:47989"),
        ] {
            let mut saved = HostLibrary::default();
            let mut old = Host::default();
            old.add_endpoint("Home", stored);
            saved.upsert(old).unwrap();
            let dir = Path::new(".")
                .join("key")
                .join(saved.list()[0].credential_id());
            for input in [
                AddInput::typed(selected).unwrap(),
                AddInput::Selected(DiscoveryCandidate::direct(selected)),
            ] {
                let add = routes
                    .check_add_with(
                        input,
                        &saved,
                        Path::new("."),
                        &Cancellation::default(),
                        &Masked,
                    )
                    .unwrap();
                assert_eq!(add.target.dir, dir, "{stored} vs {selected}");
                assert_eq!(add.target.host.preferred_address(), selected);
                assert_eq!(saved.upsert(add.host), Some(0));
                assert_eq!(saved.list()[0].connection_addresses(), [stored]);
                assert_eq!(saved.list()[0].endpoints[0].label, "Home");
            }
        }
    }

    #[test]
    fn add_alias_preserves_ports_and_rejects_identity_conflicts() {
        let mesh = Mesh::fake(Manager::new(vec![]).unwrap());
        let routes = mesh.routes();
        let mut saved = HostLibrary::default();
        let mut old = Host {
            mac: "00:01:02:03:04:05".into(),
            ..Default::default()
        };
        old.add_endpoint("Local", "10.0.0.1");
        saved.upsert(old).unwrap();
        let check = |text: &str, saved: &HostLibrary| {
            routes.check_add_with(
                AddInput::typed(text).unwrap(),
                saved,
                Path::new("."),
                &Cancellation::default(),
                &Probe::default(),
            )
        };
        assert!(check("10.0.0.1:47989", &saved).is_ok());
        assert!(check("10.0.0.9,10.0.0.1:47989", &saved).is_ok());
        assert!(check("10.0.0.2,10.0.0.1:47989", &saved).is_err());
        // The same MAC cannot authorize first pairing on another port.
        assert!(check("10.0.0.1:52000", &saved).is_err());
        // With a masked MAC a different port denotes a separate endpoint.
        let other = routes
            .check_add_with(
                AddInput::typed("10.0.0.1:52000").unwrap(),
                &saved,
                Path::new("."),
                &Cancellation::default(),
                &Masked,
            )
            .unwrap();
        assert_eq!(saved.upsert(other.host), Some(1));
        let mut conflict = HostLibrary::default();
        let mut old = saved.list()[0].clone();
        old.mac = "02:01:02:03:04:05".into();
        conflict.upsert(old).unwrap();
        assert!(check("10.0.0.1:47989", &conflict).is_err());
    }

    #[test]
    fn add_alias_cannot_choose_between_legacy_slots_even_on_fallback() {
        let mesh = Mesh::fake(Manager::new(vec![]).unwrap());
        let mut saved = HostLibrary::default();
        for address in ["10.0.0.1", "10.0.0.1:47989"] {
            let mut row = Host::default();
            row.add_endpoint("Local", address);
            saved.upsert(row).unwrap();
        }
        assert_eq!(saved.list().len(), 2);
        for text in ["10.0.0.1", "10.0.0.9,10.0.0.1:47989"] {
            assert!(mesh
                .routes()
                .check_add_with(
                    AddInput::typed(text).unwrap(),
                    &saved,
                    Path::new("."),
                    &Cancellation::default(),
                    &Masked,
                )
                .is_err());
        }
    }

    #[test]
    fn first_pairing_cannot_select_saved_credentials_via_fallback_or_mac() {
        let mesh = Mesh::fake(Manager::new(vec![]).unwrap());
        let mut saved = HostLibrary::default();
        let mut old = Host {
            mac: "00:01:02:03:04:05".into(),
            ..Default::default()
        };
        old.add_endpoint("Local", "10.0.0.1");
        saved.upsert(old).unwrap();
        let probe = Probe::default();
        let cancel = Cancellation::default();
        let routes = mesh.routes();
        let check = |text: &str| {
            routes.check_add_with(
                AddInput::typed(text).unwrap(),
                &saved,
                Path::new("."),
                &cancel,
                &probe,
            )
        };
        for text in ["10.0.0.2", "10.0.0.2,10.0.0.1"] {
            assert!(check(text).is_err());
        }
        assert!(check("10.0.0.1,10.0.0.2").is_ok());
        assert_eq!(saved.list()[0].connection_addresses(), ["10.0.0.1"]);
    }

    #[test]
    fn subnet_shortcuts_and_manual_fallbacks_keep_the_advertising_peer() {
        let events = Arc::new(Mutex::new(vec![]));
        let manager = Manager::new(vec![Box::new(Fake {
            id: ProviderId::Tailscale,
            peers: vec![Peer {
                id: "stable".into(),
                name: "Router".into(),
                online: true,
                addresses: vec!["100.64.0.1".parse().unwrap()],
                subnets: vec!["10.80.0.0/17".into()],
                ..Default::default()
            }],
            events: events.clone(),
            gate: None,
        })])
        .unwrap();
        manager.select(ProviderId::Tailscale, |_| {});
        let mesh = Mesh::fake(manager.clone());
        let routes = mesh.routes();
        let subnet = routes.subnets().unwrap().pop().unwrap();
        assert_eq!(subnet.input_prefix, "10.80.");
        assert_eq!(subnet.via, "Router");
        for wrong in ["10.80.128.8", "10.81.0.1", "pc", "10.80.0.1,10.80.0.2"] {
            assert!(AddInput::subnet(wrong, subnet.clone()).is_err());
        }
        let probe = Probe::default();
        let cancel = Cancellation::default();
        let mut saved = HostLibrary::default();
        let manual = routes
            .check_add_with(
                AddInput::typed("10.0.0.1,10.80.1.3:51111").unwrap(),
                &saved,
                Path::new("."),
                &cancel,
                &probe,
            )
            .unwrap();
        assert_eq!(
            binding(&manual.host.endpoints[1]).unwrap(),
            Some((ProviderId::Tailscale, "stable"))
        );
        assert_eq!(*events.lock().unwrap(), ["start"]);
        let selected = AddInput::subnet("10.80.1.3:51111", subnet.clone()).unwrap();
        let add = routes
            .check_add_with(selected, &saved, Path::new("."), &cancel, &probe)
            .unwrap();
        assert_eq!(
            binding(&add.host.endpoints[0]).unwrap(),
            Some((ProviderId::Tailscale, "stable"))
        );
        assert_eq!(*probe.0.borrow(), ["10.0.0.1:47989", "127.0.0.1:51111"]);
        probe.0.borrow_mut().clear();
        saved.upsert(add.host).unwrap();
        manager.link_changed(false);
        let stale = AddInput::subnet("10.80.1.3:51111", subnet).unwrap();
        assert!(routes
            .check_add_with(
                stale,
                &HostLibrary::default(),
                Path::new("."),
                &cancel,
                &probe
            )
            .is_err());
        manager.disconnect(|_| {});
        assert!(routes
            .check_add_with(
                AddInput::typed("10.80.1.3:51112").unwrap(),
                &saved,
                Path::new("."),
                &cancel,
                &probe
            )
            .is_err());
        assert!(probe.0.borrow().is_empty());
    }

    #[test]
    fn peer_persists_and_recycled_ip_never_reaches_direct_transport() {
        let events = Arc::default();
        let mut mesh = mesh(Arc::clone(&events), None);
        wait(|| mesh.status().online == 1);
        assert_eq!(mesh.status().peers, 2);
        assert!(mesh.poll());
        let routes = mesh.routes();
        let cancel = Cancellation::default();
        let mut peers = routes.discover(None, &cancel).unwrap();
        assert_eq!(peers.len(), 1);
        let candidate = peers.pop().unwrap();
        assert_eq!(candidate.provider_id, "netbird");
        assert_eq!(candidate.peer_id, "stable");
        assert_eq!(
            routes
                .candidates(vec![DiscoveryCandidate::direct("pc")])
                .unwrap()[0],
            candidate
        );
        let probe = Probe::default();
        let mut host = routes.probe_candidate(&candidate, &probe, &cancel).unwrap();
        assert_eq!(*probe.0.borrow(), ["127.0.0.1:47989"]);
        assert_eq!(*events.lock().unwrap(), ["start", "activate", "deactivate"]);
        host.add_endpoint("Local", "pc");
        let home = std::env::temp_dir().join(format!("artemis-mesh-{}", std::process::id()));
        std::fs::create_dir(&home).unwrap();
        let mut lib = Library::open(&home).unwrap();
        let i = lib.remember(host.clone()).unwrap();
        host.endpoints[0]
            .extra
            .insert("peer_id".into(), "replacement".into());
        assert!(lib.remember(host).is_err());
        lib.rename(i, "Renamed").unwrap();
        let reloaded = Library::open(&home).unwrap();
        let mut saved = reloaded.target(i).unwrap();
        assert_eq!(wake_addresses(&saved.host).unwrap(), ["pc"]);
        for address in ["192.0.2.80:12345", "[::ffff:192.0.2.80]"] {
            assert!(reloaded
                .wake_plan(
                    i,
                    WakeOnLanOverride {
                        address: address.into(),
                        ..Default::default()
                    }
                )
                .is_err());
        }
        assert_eq!(
            binding(&saved.host.endpoints[0]).unwrap(),
            Some((ProviderId::NetBird, "stable"))
        );
        assert!(saved.preflight(&probe, &cancel).is_err()); // provider absent
        saved.routes = routes.clone();
        let endpoint = saved.preflight(&probe, &cancel).unwrap();
        assert_eq!(endpoint.address.host(), "192.0.2.80");
        mesh.link_changed(false);
        wait(|| routes.candidates(vec![]).unwrap()[0].peer_id == "replacement");
        assert!(endpoint.probe(&probe).is_err());
        assert!(saved.preflight(&probe, &cancel).is_err());
        assert!(routes.probe_candidate(&candidate, &probe, &cancel).is_err());
        assert_eq!(*probe.0.borrow(), ["127.0.0.1:47989", "127.0.0.1:47989"]);
        mesh.shutdown();
        assert!(routes.manager().is_err());
        assert_eq!(events.lock().unwrap().last(), Some(&"stop"));
        for item in std::fs::read_dir(&home).unwrap() {
            std::fs::remove_file(item.unwrap().path()).unwrap();
        }
        std::fs::remove_dir(home).unwrap();
    }

    #[test]
    fn saved_tailscale_ip_uses_routing_sysmodule_only_for_pinned_connections() {
        let off = Mesh::fake(Manager::new(vec![]).unwrap());
        let mut host = Host::default();
        host.add_endpoint("Away", "100.64.1.42:51000");
        host.add_endpoint("LAN", "192.0.2.9");
        let extra = &mut host.endpoints[0].extra;
        extra.insert("provider_id".into(), "tailscale".into());
        extra.insert("peer_id".into(), "stable".into());
        let mut target = Target {
            pairing_name: String::new(),
            host,
            dir: PathBuf::new(),
            routes: off.routes(),
        };
        let cancel = Cancellation::default();
        for (pinned, routing) in [(false, true), (true, false), (true, true)] {
            let result = target.attempt_with_sysmodule(
                &cancel,
                pinned,
                true,
                |ip| {
                    assert!(pinned);
                    assert_eq!(ip.octets(), [100, 64, 1, 42]);
                    routing
                },
                |ep, inferred| {
                    assert!(inferred);
                    assert_eq!(ep.address.to_string(), "100.64.1.42:51000");
                    assert_eq!(ep.direct_path.unwrap().stream_host(), "100.64.1.42");
                    Ok(())
                },
            );
            assert_eq!(result.is_ok(), pinned && routing);
        }
        assert_eq!(
            binding(&target.host.endpoints[0]).unwrap(),
            Some((ProviderId::Tailscale, "stable"))
        );
        target.host.endpoints[0].address = "192.168.0.99".into();
        assert!(target
            .attempt_with_sysmodule(
                &cancel,
                true,
                true,
                |_| panic!("not a tailnet IP"),
                |_, _| -> Result<()> { panic!("must not fall through to LAN") }
            )
            .is_err());
    }

    #[test]
    fn pinned_saved_ip_uses_active_vpn_without_changing_the_original_record() {
        let events = Arc::default();
        let mesh = mesh(Arc::clone(&events), None);
        wait(|| mesh.status().online == 1);
        let mut host = Host::default();
        host.add_endpoint("Remote", "192.0.2.80");
        host.add_endpoint("Other", "10.0.0.1");
        let target = Target {
            pairing_name: String::new(),
            host,
            dir: PathBuf::new(),
            routes: mesh.routes(),
        };
        let mut calls = 0;
        let err = target
            .route_attempts(
                &Cancellation::default(),
                true,
                |endpoint, inferred| -> Result<()> {
                    calls += 1;
                    assert!(inferred && endpoint.direct_path.is_none());
                    Err("fixture: certificate mismatch".into())
                },
            )
            .unwrap_err();
        assert_eq!(calls, 1);
        assert!(err.to_string().contains("certificate mismatch"));
        assert_eq!(binding(&target.host.endpoints[0]).unwrap(), None);
        assert_eq!(*events.lock().unwrap(), ["start", "activate", "deactivate"]);
    }

    #[test]
    fn vpn_fallback_releases_the_first_lease_and_renews_the_read_deadline() {
        let events = Arc::default();
        let mesh = mesh(Arc::clone(&events), None);
        wait(|| mesh.status().online == 1);
        let mut host = Host::default();
        host.add_endpoint("First", "192.0.2.80:50000");
        host.add_endpoint("Second", "192.0.2.80:51000");
        for saved in &mut host.endpoints {
            saved.extra.insert("provider_id".into(), "netbird".into());
            saved.extra.insert("peer_id".into(), "stable".into());
        }
        let target = Target {
            pairing_name: String::new(),
            host,
            dir: PathBuf::new(),
            routes: mesh.routes(),
        };
        let cancel = Cancellation::default();
        let mut attempts = 0;
        target
            .route_attempts(&cancel, true, |endpoint, _| {
                assert!(endpoint.direct_path.is_none());
                assert!(cancel
                    .progress
                    .read_in_budget(Instant::now() + Duration::from_secs(21)));
                attempts += 1;
                if attempts == 1 {
                    // Exhaust the first budget without sleeping on a real VPN.
                    cancel.progress.allow_read(0);
                    return Err("transport timeout".into());
                }
                Ok(())
            })
            .unwrap();
        assert_eq!(attempts, 2);
        assert_eq!(
            *events.lock().unwrap(),
            ["start", "activate", "deactivate", "activate", "deactivate"]
        );
    }

    #[test]
    fn failed_app_list_falls_back_only_for_idempotent_reads() {
        #[derive(Clone, Default)]
        struct Read(std::rc::Rc<RefCell<Vec<String>>>);
        impl Transport for Read {
            fn send(&self, url: &str, request: &artemis_host::Request) -> Result<Vec<u8>> {
                self.0
                    .borrow_mut()
                    .push(url.split('?').next().unwrap().to_owned());
                if request.path.starts_with("/serverinfo?") {
                    return Ok(include_bytes!("../../host/tests/server.xml").to_vec());
                }
                assert!(request.https && request.path.starts_with("/applist?"));
                if url.starts_with("https://first:") {
                    return Err("Timed out".into());
                }
                Ok(br#"<root status_code="200"><App><ID>7</ID><AppTitle>Desktop</AppTitle></App></root>"#.to_vec())
            }
        }
        let mesh = Mesh::fake(Manager::new(vec![]).unwrap());
        let mut host = Host::default();
        host.add_endpoint("Local", "first");
        host.add_endpoint("Local", "second");
        let target = Target {
            pairing_name: String::new(),
            host,
            dir: PathBuf::new(),
            routes: mesh.routes(),
        };
        let read = Read::default();
        let cancel = Cancellation::default();
        let (connected, apps) = target.applications_with(&read, &cancel).unwrap();
        assert!(cancel
            .progress
            .read_in_budget(Instant::now() + Duration::from_secs(21)));
        assert_eq!(connected.address().host(), "second");
        assert_eq!(apps[0].id, 7);
        assert_eq!(
            *read.0.borrow(),
            [
                "http://first:47989/serverinfo",
                "https://first:47984/serverinfo",
                "https://first:47984/applist",
                "http://second:47989/serverinfo",
                "https://second:47984/serverinfo",
                "https://second:47984/applist",
            ]
        );
    }

    #[test]
    fn priority_preflight_falls_back_before_pin_and_fails_closed_on_refused_tunnel() {
        let mesh = mesh(Arc::default(), None);
        wait(|| mesh.status().online == 1);
        let probe = Probe::default();
        let cancel = Cancellation::default();
        let mut host = Host::default();
        host.add_endpoint("Local", "10.0.0.1:51000");
        host.add_endpoint("Local", "10.0.0.9");
        host.endpoints[1].priority = -1;
        let mut target = Target {
            pairing_name: String::new(),
            host,
            dir: PathBuf::new(),
            routes: mesh.routes(),
        };
        target.preflight(&probe, &cancel).unwrap();
        assert_eq!(*probe.0.borrow(), ["10.0.0.9:47989", "10.0.0.1:51000"]);
        let route = &mut target.host.endpoints[1];
        route.address = "192.0.2.80:55555".into();
        route.extra.insert("provider_id".into(), "netbird".into());
        assert!(target.preflight(&probe, &cancel).is_err());
        target.host.endpoints[1]
            .extra
            .insert("peer_id".into(), "stable".into());
        assert!(target.preflight(&probe, &cancel).is_err());
        cancel.cancel();
        assert!(target.preflight(&probe, &cancel).is_err());
        assert_eq!(probe.0.borrow().len(), 2);
    }

    #[test]
    fn direct_exit_preserves_the_pinned_answer_and_selection() {
        let off = Mesh::fake(Manager::new(vec![]).unwrap());
        let mut path = DirectPath {
            routes: off.routes(),
            vpn_active: false,
            ip: None,
            stream_host: "pc.invalid".into(),
            lan: false,
            #[cfg(feature = "switch-usb-probe")]
            usb: None,
        };
        // An old or unresolved route must never ask the transport to dial
        // by name at exit.
        assert!(path.exit_ip().is_err());
        for host in ["10.0.0.1", "2001:db8::7", "::ffff:10.0.0.1"] {
            let ep = off
                .routes()
                .direct(host.parse().unwrap(), &Cancellation::default(), Ok)
                .unwrap();
            assert_eq!(
                ep.direct_path.unwrap().exit_ip().unwrap(),
                Some(host.parse().unwrap())
            );
        }
        let mesh = mesh(Arc::default(), None);
        wait(|| mesh.status().online == 1);
        path.routes = mesh.routes();
        path.ip = Some("10.0.0.1".parse().unwrap());
        assert!(path.exit_ip().is_err());
        path.vpn_active = true;
        path.ip = Some("::ffff:192.0.2.80".parse().unwrap());
        assert!(path.exit_ip().is_err());
        path.ip = Some("10.0.0.1".parse().unwrap());
        wait(|| path.exit_ip().is_ok_and(|ip| ip == path.ip));
        mesh.set_pending_for_test(true);
        assert!(path.exit_ip().is_err());
    }

    #[test]
    fn active_peer_cannot_be_dialed_directly_or_displaced_by_route_checks() {
        let events = Arc::default();
        let mesh = mesh(Arc::clone(&events), None);
        wait(|| mesh.status().online == 1);
        let routes = mesh.routes();
        let manager = routes.manager().unwrap();
        let lease = manager
            .acquire_peer(ProviderId::NetBird, "stable", "192.0.2.80")
            .unwrap();
        let cancel = Cancellation::default();
        let probe = Probe::default();
        let mut host = Host::default();
        host.add_endpoint("Remote", "192.0.2.80:50000");
        host.add_endpoint("Local", "10.0.0.1");
        let target = Target {
            pairing_name: String::new(),
            host,
            dir: PathBuf::new(),
            routes: routes.clone(),
        };
        assert!(target.preflight(&probe, &cancel).is_err());
        assert!(routes
            .probe_candidate(&DiscoveryCandidate::direct("192.0.2.80"), &probe, &cancel)
            .is_err());
        assert!(routes
            .direct("[::ffff:192.0.2.80]".parse().unwrap(), &cancel, Ok)
            .is_err());
        let loopback = routes
            .direct("localhost".parse().unwrap(), &cancel, Ok)
            .unwrap();
        assert!(loopback
            .direct_path
            .unwrap()
            .checked_ip()
            .unwrap()
            .unwrap()
            .is_loopback());
        let name: Address = "host.invalid:50000".parse().unwrap();
        let local = "10.0.0.1".parse().unwrap();
        assert!(routes
            .direct_with_answers(
                name.clone(),
                &[local, "192.0.2.80".parse().unwrap()],
                true,
                &cancel,
                Ok
            )
            .is_err());
        assert!(probe.0.borrow().is_empty());
        let direct = routes
            .direct_with_answers(name.clone(), &[local], true, &cancel, Ok)
            .unwrap();
        let connected = direct.connect(probe).unwrap();
        assert_eq!(connected.address(), &name);
        assert_eq!(connected.stream_address(), "10.0.0.1");
        assert!(lease.connect_address().is_ok());
        assert_eq!(*events.lock().unwrap(), ["start", "activate"]);
        mesh.set_pending_for_test(true);
        assert!(connected.box_art(1).is_err());
    }

    #[test]
    fn dns_preflight_retries_then_keeps_one_checked_address_for_every_request() {
        #[derive(Clone, Default)]
        struct ProbeIps(std::rc::Rc<RefCell<Vec<IpAddr>>>);
        impl Transport for ProbeIps {
            fn send(&self, _: &str, _: &artemis_host::Request) -> Result<Vec<u8>> {
                panic!("must never resolve the name a second time")
            }
            fn send_resolved(
                &self,
                url: &str,
                _: &artemis_host::Request,
                ip: IpAddr,
                _: Option<&Cancellation>,
            ) -> Result<Vec<u8>> {
                assert!(url.contains("://desk.invalid:"));
                self.0.borrow_mut().push(ip);
                if ip.is_ipv6() {
                    return Err("unreachable".into());
                }
                Ok(include_bytes!("../../host/tests/server.xml").to_vec())
            }
        }
        let mesh = mesh(Arc::default(), None);
        wait(|| mesh.status().online == 1);
        let routes = mesh.routes();
        let name = "desk.invalid:50000".parse::<Address>().unwrap();
        let first = "2001:db8::1".parse::<IpAddr>().unwrap();
        let next = "10.0.0.1".parse::<IpAddr>().unwrap();
        let cancel = Cancellation::default();
        let off = Mesh::fake(Manager::new(vec![]).unwrap());
        for (route, active) in [(off.routes(), false), (routes.clone(), true)] {
            let probe = ProbeIps::default();
            let endpoint = route
                .direct_with_answers(
                    name.clone(),
                    &[first, first, next],
                    active,
                    &cancel,
                    |endpoint| {
                        endpoint.probe(&probe)?;
                        Ok(endpoint)
                    },
                )
                .unwrap();
            let connected = endpoint.connect(probe.clone()).unwrap();
            assert_eq!(connected.address(), &name);
            assert_eq!(connected.stream_address(), "10.0.0.1");
            let path = endpoint.direct_path.unwrap();
            wait(|| path.exit_ip().is_ok_and(|ip| ip == Some(next)));
            assert_eq!(*probe.0.borrow(), [first, next, next, next]);
        }
        let mut count = 0;
        let result = routes.direct_with_answers(
            name.clone(),
            &[first, "192.0.2.80".parse().unwrap()],
            true,
            &cancel,
            |_| {
                count += 1;
                Ok(())
            },
        );
        assert!(result.is_err());
        assert_eq!(count, 0);
        let result: Result<()> =
            routes.direct_with_answers(name, &[first, next], true, &cancel, |_| {
                count += 1;
                cancel.cancel();
                Err("failed".into())
            });
        assert!(result.is_err());
        assert_eq!(count, 1);
    }

    #[test]
    fn pending_peer_table_blocks_manual_saved_and_wake_traffic() {
        let events = Arc::default();
        let manager = Manager::new(vec![Box::new(Fake {
            id: ProviderId::NetBird,
            peers: vec![],
            events: Arc::clone(&events),
            gate: None,
        })])
        .unwrap();
        let mut mesh = Mesh::fake(manager);
        let settings = artemis_settings::GlobalSettings {
            remote_access_provider: 2,
            ..Default::default()
        };
        mesh.effect(&settings, &Effect::Connect(2)).unwrap();
        wait(|| mesh.routes().manager().is_ok());
        assert!(mesh.pending());
        let routes = mesh.routes();
        let cancel = Cancellation::default();
        let probe = Probe::default();
        let address = "127.0.0.1";
        assert!(routes
            .lookup_with(address.parse().unwrap(), &probe, &cancel)
            .is_err());
        assert!(routes
            .probe_candidate(&DiscoveryCandidate::direct(address), &probe, &cancel)
            .is_err());
        let mut host = Host::default();
        host.add_endpoint("Remote", address);
        let target = Target {
            pairing_name: String::new(),
            host,
            dir: PathBuf::new(),
            routes: routes.clone(),
        };
        assert!(target.preflight(&probe, &cancel).is_err());
        assert!(probe.0.borrow().is_empty());
        let plan = WakePlan {
            mac: "00:01:02:03:04:05".into(),
            addresses: vec![address.to_owned()],
            settings: WakeOnLanOverride::default(),
            routes,
            blocked: Default::default(),
        };
        assert_eq!(
            plan.send(Broadcast::Disabled, &cancel)
                .unwrap_err()
                .to_string(),
            "Waiting for VPN routes"
        );
        assert_eq!(*events.lock().unwrap(), ["start"]);
    }

    #[test]
    fn manual_wireguard_lookup_saves_identity_and_honors_custom_ports() {
        let manager = Manager::new(vec![Box::new(Fake {
            id: ProviderId::WireGuard,
            peers: vec![],
            events: Arc::default(),
            gate: None,
        })])
        .unwrap();
        let mut mesh = Mesh::fake(manager);
        let settings = artemis_settings::GlobalSettings {
            remote_access_provider: 1,
            ..Default::default()
        };
        mesh.effect(&settings, &Effect::Connect(1)).unwrap();
        wait(|| mesh.wireguard_running());
        let routes = mesh.routes();
        assert!(routes.candidates(vec![]).unwrap().is_empty());
        let probe = Probe::default();
        let cancel = Cancellation::default();
        assert!(routes
            .direct("192.0.2.5:51000".parse().unwrap(), &cancel, Ok)
            .is_err());
        assert!(!routes.manager().unwrap().has_route());
        let host = routes
            .lookup_with("192.0.2.5:51000".parse().unwrap(), &probe, &cancel)
            .unwrap();
        assert_eq!(
            binding(&host.endpoints[0]).unwrap(),
            Some((ProviderId::WireGuard, "stable"))
        );
        assert_eq!(host.preferred_address(), "192.0.2.5:51000");
        let lan = routes
            .lookup_with("10.0.0.1".parse().unwrap(), &probe, &cancel)
            .unwrap();
        assert_eq!(binding(&lan.endpoints[0]).unwrap(), None);
        assert_eq!(*probe.0.borrow(), ["127.0.0.1:51000", "10.0.0.1:47989"]);
        mesh.effect(&settings, &Effect::Disconnect).unwrap();
        wait(|| mesh.routes().manager().is_ok());
        assert!(!mesh.wireguard_running());
        assert!(routes.manager().is_err());
        assert!(mesh
            .routes()
            .endpoint(
                host.preferred_address(),
                binding(&host.endpoints[0]).unwrap(),
                &cancel
            )
            .is_err());
    }

    #[test]
    fn wake_checks_resolved_loopback_against_an_offline_peer_before_sending() {
        let mesh = Mesh::fake(Manager::new(vec![]).unwrap());
        let listener = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let plan = WakePlan {
            mac: "00:11:22:33:44:55".into(),
            settings: WakeOnLanOverride {
                address: "localhost".into(),
                port: listener.local_addr().unwrap().port(),
                ..Default::default()
            },
            addresses: vec!["127.0.0.1".into()],
            blocked: ["127.0.0.1".to_owned(), "::1".to_owned()].into(),
            routes: mesh.routes(),
        };
        assert!(plan
            .send(Broadcast::Disabled, &Cancellation::default())
            .is_err());
        assert_eq!(
            listener.recv_from(&mut [0; 128]).unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
        let direct = mesh
            .routes()
            .direct("pc.invalid".parse().unwrap(), &Cancellation::default(), Ok)
            .unwrap();
        mesh.set_pending_for_test(true);
        let probe = Probe::default();
        assert!(direct.probe(&probe).is_err());
        assert!(probe.0.borrow().is_empty());
    }

    #[test]
    fn shutdown_joins_blocked_start_and_skips_obsolete_reconnect() {
        let events = Arc::default();
        let (tx, rx) = mpsc::channel();
        let mut mesh = mesh(Arc::clone(&events), Some(rx));
        wait(|| !events.lock().unwrap().is_empty());
        let old = mesh.routes();
        let g = artemis_settings::GlobalSettings {
            remote_access_provider: 2,
            ..Default::default()
        };
        mesh.effect(&g, &Effect::ReconnectNetBird).unwrap();
        mesh.effect(&g, &Effect::Disconnect).unwrap();
        assert!(old.manager().is_err());
        tx.send(()).unwrap();
        mesh.shutdown();
        assert_eq!(*events.lock().unwrap(), ["start", "stop"]);
        assert!(mesh.effect(&g, &Effect::Connect(2)).is_err());
    }
}
