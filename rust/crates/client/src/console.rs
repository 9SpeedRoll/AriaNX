//! Switch host browser. Only the platform shell handles keyboard, settings,
//! streaming and web applets. The browser owns navigation and confirmations.
use crate::control::{Connected, Result};
use crate::desktop::Desktop;
use crate::hosts::{
    AddInput, AddOutcome, Addition, Applications, Forgotten, Library, PendingPin, Recovered,
};
use crate::pair::{generate_pin, Cancellation, Link};
use artemis_discovery::wol::{Broadcast, WakeOnLanOverridesStore};
pub use artemis_discovery::DiscoveryCandidate;
use artemis_host::App;
pub use artemis_host_ui::keys::{B, PLUS};
use artemis_host_ui::{Browser, Effect, Model, ProfileAction, Subnet};
use artemis_library::Host;
use artemis_settings::Profile;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::thread::{Builder, JoinHandle};
#[cfg(test)]
use std::time::Duration;

#[allow(clippy::large_enum_variant)] // Moved directly into the platform worker.
pub enum Action {
    #[cfg(target_os = "horizon")]
    CombinationTest(usize),
    #[cfg(all(feature = "switch-usb-probe", any(test, target_os = "horizon")))]
    AriaLink,
    #[cfg(any(test, target_os = "horizon"))]
    Benchmarks,
    About,
    Keyboard {
        title: String,
        initial: String,
    },
    Preferences {
        host: Option<usize>,
    },
    Launch {
        host: Connected<Desktop>,
        app: App,
        profile: Profile,
        encrypted: bool,
        input_only: bool,
    },
    Web(String),
}

#[cfg(any(test, target_os = "horizon"))]
impl Action {
    /// Only a video renderer may take the browser's default window.
    pub(crate) fn needs_video_window(&self, media_enabled: bool) -> bool {
        media_enabled
            && matches!(
                self,
                Self::Launch {
                    input_only: false,
                    ..
                }
            )
    }
}

mod connection_test;
mod integration;
mod reload;
mod stream_error;
mod wake;
use connection_test::{
    BitrateOverride, ConnectionTestOutcome, ConnectionTestScreen, LaunchBinding, ScreenEffect,
};
use reload::Reload;

enum Text {
    Retired,
    Address,
    Subnet(Subnet),
    Search,
    Endpoint(usize, usize, artemis_host_ui::EndpointAction),
    Host(usize),
    WakeMac(String),
    Profile(String),
}

enum Reply {
    Found(Host),
    CheckAdd(Box<Addition>),
    Forgotten(Box<Forgotten>),
    Recovered(Box<Recovered>),
    Discovered(Vec<DiscoveryCandidate>, Vec<Subnet>),
    Checked(usize, artemis_host_ui::HostStatus),
    PairAdded(Host, Box<PendingPin>),
    Paired(usize, Box<PendingPin>),
    RouteReview(Box<crate::hosts::RouteReview>),
    RouteVerified(Box<crate::hosts::VerifiedRoute>),
    RouteConnected(Box<crate::hosts::VerifiedRoute>),
    Alternate(
        Box<crate::hosts::VerifiedRoute>,
        usize,
        artemis_host_ui::EndpointAction,
    ),
    Apps(usize, Box<Applications>),
    ConnectionTest(Box<ConnectionTestOutcome>),
    Quit(Result<()>),
}

#[derive(Clone, Copy, Debug)]
enum PairSource {
    Add,
    Connect,
    Renew,
    Forgotten,
    Route,
}

enum Retry {
    Add(AddInput),
    Connect(usize, String),
    Launch(Relaunch),
}

/// The app of the last launch, so a failed stream can start it again.
struct Relaunch {
    host: usize,
    identity: String,
    app: artemis_host::App,
    input_only: bool,
}

struct Pending {
    task: JoinHandle<Result<Reply>>,
    started: std::time::Instant,
    host_check: Option<std::time::Instant>,
    connection_progress: Option<std::sync::Arc<crate::control::ConnectionTestProgress>>,
    quit_check: bool,
    cancel: Cancellation,
    pairing: Option<(String, String)>,
    retry: Option<Retry>,
    reload: Reload,
    notice: Option<String>,
}

impl Pending {
    fn spawn(
        cancel: Cancellation,
        work: impl FnOnce(Cancellation) -> Result<Reply> + Send + 'static,
    ) -> Result<Self> {
        let token = cancel.clone();
        let task = Builder::new()
            .stack_size(2 * 1024 * 1024)
            .spawn(move || work(token))?;
        Ok(Self {
            task,
            started: std::time::Instant::now(),
            host_check: None,
            connection_progress: None,
            quit_check: false,
            cancel,
            pairing: None,
            retry: None,
            reload: Reload::Other,
            notice: None,
        })
    }
}

/// A blocking native LAN search run on the same cancellable worker as mDNS.
pub type Discovery = fn(&Cancellation) -> Result<Vec<DiscoveryCandidate>>;

pub struct Console {
    discovery: Option<Discovery>,
    // The initial Add Host search must leave the keyboard and navigation usable.
    auto_scan: Option<Pending>,
    system_locale: String,
    executable: Option<PathBuf>,
    art: crate::art::ArtWorker,
    shortcut: Option<crate::launch_links::Pending>,
    exit_prompt: bool,
    route_review: Option<Box<crate::hosts::RouteReview>>,
    forgotten: Option<Box<Forgotten>>,
    library: Library,
    browser: Browser,
    first_graphical_frame: bool,
    apps: Option<Box<Applications>>,
    wol: Option<WakeOnLanOverridesStore>,
    network: Option<(Ipv4Addr, Ipv4Addr)>,
    network_sampled: bool,
    gateway: [u8; 4],
    network_profile: Option<[u8; 16]>,
    pending: Option<Pending>,
    retiring_check: Option<(&'static str, JoinHandle<Result<Reply>>)>,
    pairing_count: u32,
    pairing_events: std::collections::VecDeque<String>,
    // A saved row number alone can refer to a different host after deletion.
    watched: Option<(usize, crate::hosts::Target)>,
    network_invalidated: bool,
    wake_link: bool,
    // One read-only reconnect, cancelled by subsequent navigation.
    wake_host: Option<Box<wake::Wake>>,
    link: Link,
    action: Option<Action>,
    profile_action: Option<ProfileAction>,
    settings_tab: Option<usize>,
    text: Option<Text>,
    message: String,
    stream_error: Option<String>,
    retry: Option<Retry>,
    launched: Option<Relaunch>,
    /// Waiting for a fresh app list before launching again.
    relaunch: Option<Relaunch>,
    connection_test: Option<ConnectionTestScreen>,
    next_stream_bitrate: Option<BitrateOverride>,
}

fn model<'a>(
    library: &'a Library,
    apps: Option<&'a Applications>,
    wol: Option<&'a WakeOnLanOverridesStore>,
) -> Model<'a> {
    Model {
        hosts: &library.hosts,
        profiles: &library.profiles,
        apps: apps.map(|a| artemis_host_ui::Connected {
            info: a.host.info(),
            identity: a.identity.as_ref(),
            apps: &a.apps,
            // The web service has its own port, independent of GameStream.
            address: a.host.address().host(),
        }),
        wol,
        show_web_config: library.settings.global.show_host_web_config,
    }
}

impl Console {
    pub fn new(library: Library) -> Self {
        Self::with_locale(library, crate::preferences::locale())
    }

    /// Resolve the system locale once on the UI thread. The saved language
    /// can change whenever the settings menu returns.
    pub fn with_locale(library: Library, system_locale: String) -> Self {
        let wol = WakeOnLanOverridesStore::load(library.home()).ok();
        Self {
            system_locale,
            executable: None,
            art: crate::art::ArtWorker::new(library.home()),
            shortcut: None,
            exit_prompt: false,
            route_review: None,
            forgotten: None,
            library,
            browser: Browser::default(),
            first_graphical_frame: true,
            apps: None,
            wol,
            network: None,
            network_sampled: false,
            gateway: [0; 4],
            network_profile: None,
            discovery: None,
            auto_scan: None,
            pending: None,
            retiring_check: None,
            pairing_count: 0,
            pairing_events: Default::default(),
            watched: None,
            network_invalidated: false,
            wake_link: false,
            wake_host: None,
            link: Link::default(),
            action: None,
            profile_action: None,
            settings_tab: None,
            text: None,
            message: String::new(),
            stream_error: None,
            launched: None,
            relaunch: None,
            retry: None,
            connection_test: None,
            next_stream_bitrate: None,
        }
    }

    pub fn catalog(&self) -> Option<crate::localized::SharedCatalog> {
        crate::localized::catalog(
            &self.library.settings.global.app_locale,
            &self.system_locale,
        )
    }

    pub fn library_mut(&mut self) -> &mut Library {
        &mut self.library
    }

    pub fn host_index(&self) -> usize {
        self.browser.host_index()
    }

    pub fn launch_args(&mut self, args: &[u8]) -> Result<()> {
        if self.pending.is_some() || self.apps.is_some() || self.shortcut.is_some() {
            return Err("Already connected or busy".into());
        }
        use crate::launch_links::{from_forwarder, switch_executable, Pending, MAX_ARGV, RUST_NRO};
        self.executable = None;
        let Some(packed) = args.strip_suffix(&[0]).filter(|_| args.len() <= MAX_ARGV) else {
            return Ok(());
        };
        let mut fields = packed.split(|&b| b == 0);
        let Some(name) = fields.next().and_then(|s| std::str::from_utf8(s).ok()) else {
            return Ok(());
        };
        let link = if let Some(source) = switch_executable(name) {
            // Only the main Rust NRO receives direct launch arguments. A
            // shortcut's embedded host and app binding cannot be overridden.
            let main = source == Path::new(RUST_NRO);
            let link = if main {
                Pending::primary(args, &self.library.hosts, Path::new("sdmc:/switch"))
            } else if fields.next().is_none() {
                from_forwarder(&source, &self.library.hosts)
            } else {
                return Ok(());
            };
            self.executable = Some(source);
            link
        } else if cfg!(target_os = "horizon")
            || name.starts_with("sdmc:")
            || name.starts_with("/switch/")
        {
            // A renamed or legacy executable can still show the browser.
            // Never copy from it or treat it as an updater target.
            None
        } else {
            Pending::parse(args, &self.library.hosts)
        };
        if let Some(link) = link {
            self.open_link(link)?;
        }
        Ok(())
    }

    fn open_link(&mut self, link: crate::launch_links::Pending) -> Result<()> {
        self.clear_connection_test();
        let index = link.host();
        if !self.library.target(index)?.has_pin()? {
            if link.is_favorite() {
                self.message = "Pair this host before launching a favorite.".into();
            }
            return Ok(());
        }
        if self.library.mesh.pending() && !self.library.target(index)?.has_lan() {
            self.message = "Waiting for remote access...    B  Cancel".into();
        } else {
            self.load_apps(index)?;
        }
        self.shortcut = Some(link);
        Ok(())
    }

    pub fn executable(&self) -> Option<&Path> {
        self.executable.as_deref()
    }

    #[cfg(any(test, target_os = "horizon"))]
    pub(crate) fn network_available(&self) -> bool {
        self.network.is_some()
    }

    pub fn network(&mut self, ip: [u8; 4], netmask: [u8; 4]) {
        self.network_on(ip, netmask, [0; 4], [0; 16]);
    }

    pub(crate) fn network_on(
        &mut self,
        ip: [u8; 4],
        netmask: [u8; 4],
        gateway: [u8; 4],
        uuid: [u8; 16],
    ) {
        if let Some(wake) = &mut self.wake_host {
            wake.sampled = true;
        }
        let ip = Ipv4Addr::from(ip);
        let mask = Ipv4Addr::from(netmask);
        let bits = u32::from(mask);
        let old = self.network;
        self.network_sampled = true;
        self.network = (!ip.is_unspecified()
            && !ip.is_multicast()
            && !ip.is_broadcast()
            && bits != 0
            && bits.leading_ones() == bits.count_ones())
        .then_some((ip, mask));
        // Two saved networks can assign the very same IPv4 configuration.
        // If the optional UUID is unavailable, remember the last known one
        // only until disconnect or another definite interface change.
        let profile = (self.network.is_some() && uuid != [0; 16]).then_some(uuid);
        let gateway = if self.network.is_some() {
            gateway
        } else {
            [0; 4]
        };
        let changed = old != self.network
            || self.gateway != gateway
            || self
                .network_profile
                .zip(profile)
                .is_some_and(|(a, b)| a != b);
        self.gateway = gateway;
        if changed || profile.is_some() {
            self.network_profile = profile;
        }
        let resumed = self.network.is_some() && std::mem::take(&mut self.wake_link);
        if resumed && !changed {
            self.library.mesh.link_changed(true);
        }
        if changed {
            self.link.retire();
            self.browser.clear_status();
            self.clear_connection_test();
            if self.watched.is_some()
                || self.pending.as_ref().is_some_and(|p| p.cancel.stale_link())
                || self.shortcut.is_some()
                || self.browser.network_confirmation()
                || self.browser.page() == artemis_host_ui::Page::Discovery
                || matches!(self.text, Some(Text::Address | Text::Subnet(_)))
            {
                self.forgotten = None;
                self.route_review = None;
                let keyboard_open = self.text.is_some() && self.action.is_none();
                self.expire_connection();
                if keyboard_open {
                    // Drain the applet's result without acting on stale text.
                    self.text = Some(Text::Retired);
                }
                // update_network can run between hit testing the old app grid
                // and input dispatch. Do not reinterpret that tap on Hosts.
                self.network_invalidated = true;
            }
            if old.is_some() {
                self.library.mesh.link_changed(false);
            }
            if self.network.is_some() {
                self.library.mesh.link_changed(true);
            }
        }
    }

    /// Typed navigation for native frontends. Labels can contain host names
    /// or translated text and must never be used to decide the next action.
    pub fn browser(&self) -> &Browser {
        &self.browser
    }

    /// See [`Browser::row_kinds`].
    pub fn row_kinds(&self) -> Vec<&'static str> {
        let (apps, wol) = (self.apps.as_deref(), self.wol.as_ref());
        self.browser.row_kinds(model(&self.library, apps, wol))
    }

    pub fn take_action(&mut self) -> Option<Action> {
        self.action.take()
    }

    #[cfg(any(test, target_os = "horizon"))]
    pub(crate) fn return_to_browser_tab(
        &mut self,
        index: usize,
        bottom: Option<usize>,
    ) -> Result<bool> {
        self.browser.restore_tab_bottom(bottom);
        self.touch(artemis_display::Action::Tab(index))
    }

    pub fn take_settings_tab(&mut self) -> Option<usize> {
        self.settings_tab.take()
    }

    pub fn take_profile_action(&mut self) -> Option<ProfileAction> {
        self.profile_action.take()
    }

    fn keyboard(&mut self, text: Text, title: &str, initial: String) {
        let initial = initial
            .chars()
            .filter(|c| !c.is_control())
            .take(256)
            .collect();
        self.text = Some(text);
        self.action = Some(Action::Keyboard {
            title: self
                .catalog()
                .as_deref()
                .map_or(title, |c| crate::localized::keyboard(c, title))
                .into(),
            initial,
        });
    }

    /// None dismisses the keyboard without changing the model.
    pub fn text(&mut self, value: Option<&str>) -> Result<()> {
        let field = self.text.take().ok_or("No active keyboard")?;
        let Some(value) = value else { return Ok(()) };
        match field {
            Text::Retired => (),
            Text::Address => self.add(AddInput::typed(value)?)?,
            Text::Subnet(network) => self.add(AddInput::subnet(value, network)?)?,
            Text::Search => self.browser.search(value),
            Text::Endpoint(h, i, a) => {
                use artemis_host_ui::EndpointAction::{Add, Edit};
                if matches!(a, Add | Edit)
                    && !self
                        .library
                        .mesh
                        .routes()
                        .manual(value.trim().parse()?)?
                        .is_direct()
                {
                    let target = self.library.target(h)?;
                    let address = value.trim().parse()?;
                    self.start(
                        "Verifying host certificate...    B  Cancel",
                        move |cancel| {
                            let review = target.alternate(h, address)?;
                            Ok(Reply::Alternate(
                                Box::new(review.verify(None, cancel)?),
                                i,
                                a,
                            ))
                        },
                    )?;
                    return Ok(());
                }
                self.library.change_endpoint(h, i, a, value)?;
                self.browser.clear_status();
            }
            Text::Host(host) => self.library.rename(host, value)?,
            Text::WakeMac(key) => {
                let mac = if value.trim().is_empty() {
                    String::new()
                } else {
                    artemis_discovery::wol::normalize_mac_address(value)
                        .ok_or("Enter 12 hex digits, e.g. AABBCCDDEEFF. All zeros are invalid.")?
                };
                let mut store = WakeOnLanOverridesStore::load(self.library.home())?;
                let mut config = store.get(&key);
                config.mac = mac;
                store.set(&key, config);
                store.save(self.library.home())?;
                self.wol = Some(store);
                self.message = "Wake-on-LAN MAC saved".into();
            }
            Text::Profile(id) => self.library.rename_profile(&id, value)?,
        }
        Ok(())
    }

    fn start(
        &mut self,
        message: impl Into<String>,
        work: impl FnOnce(Cancellation) -> Result<Reply> + Send + 'static,
    ) -> Result<()> {
        self.start_with(self.link.token(), message, work)
    }

    fn start_with(
        &mut self,
        cancel: Cancellation,
        message: impl Into<String>,
        work: impl FnOnce(Cancellation) -> Result<Reply> + Send + 'static,
    ) -> Result<()> {
        if self.pending.is_some() {
            return Err("Already busy".into());
        }
        #[cfg(any(test, target_os = "horizon"))]
        crate::app_lifecycle::watch_link(&self.link);
        self.pending = Some(Pending::spawn(cancel, work)?);
        self.message = message.into();
        Ok(())
    }

    fn check_worker_available(&mut self) -> Result<()> {
        self.reap_check();
        if self.retiring_check.is_some() {
            return Err("Previous check is still closing. Retry in a moment.".into());
        }
        Ok(())
    }

    fn start_host_check(
        &mut self,
        work: impl FnOnce(Cancellation) -> Result<Reply> + Send + 'static,
    ) -> Result<()> {
        self.check_worker_available()?;
        self.start("Checking host...    B  Cancel", work)?;
        self.pending.as_mut().unwrap().host_check = Some(std::time::Instant::now());
        self.pair_event("PC check started".into());
        Ok(())
    }

    fn reap_check(&mut self) {
        if self
            .retiring_check
            .as_ref()
            .is_some_and(|(_, task)| task.is_finished())
        {
            let (label, task) = self.retiring_check.take().unwrap();
            let _ = task.join();
            self.pair_event(format!("{label} worker stopped"));
        }
    }

    // Only read-only probes can retire. Never publish a late result or allow
    // repeated retries to accumulate workers. Join before socket shutdown.
    fn retire_check(&mut self) -> bool {
        self.reap_check();
        let Some(pending) = self.pending.as_ref() else {
            return false;
        };
        let refreshing = matches!(pending.reload, Reload::Required | Reload::Wake);
        let (label, start) = match pending.host_check {
            Some(start) => ("PC check", start),
            None if refreshing => ("App refresh", pending.started),
            None if pending.quit_check => ("Quit check", pending.started),
            None => return false,
        };
        let elapsed = start.elapsed();
        let cancelled = pending.cancel.cancelled();
        if !cancelled
            && (elapsed < std::time::Duration::from_secs(20)
                || (pending.host_check.is_none()
                    && pending
                        .cancel
                        .progress
                        .read_in_budget(std::time::Instant::now())))
        {
            return false;
        }
        pending.cancel.cancel();
        if pending.quit_check && pending.cancel.committed() {
            return false;
        }
        let pending = self.pending.take().unwrap();
        self.retiring_check = Some((label, pending.task));
        let result = if cancelled { "cancelled" } else { "timed out" };
        self.pair_event(format!(
            "{label} {result} last_stage={} elapsed_ms={}",
            pending.cancel.progress.host_stage(),
            elapsed.as_millis()
        ));
        if matches!(pending.reload, Reload::Wake) {
            self.watched = None;
            if !cancelled {
                self.wake_failed(std::time::Instant::now());
            }
            return true;
        }
        if refreshing || pending.quit_check {
            self.discard_apps();
        } else if self.apps.is_none() {
            self.watched = None;
        }
        if !pending.cancel.stale_link() {
            self.message.clear();
            if !cancelled {
                self.error(if refreshing {
                    "App list refresh timed out. Choose Connect to retry."
                } else if pending.quit_check {
                    "Quit check timed out. No quit sent. Choose Connect to retry."
                } else {
                    "Host check timed out after 20s. Check the PC and VPN."
                });
                if let Some(retry) = pending.retry {
                    self.retry = Some(retry);
                    self.stream_error = Some(std::mem::take(&mut self.message));
                }
            }
        }
        true
    }

    /// One prompt per worker. A redraw or a busy input cannot mint another PIN.
    fn authenticate(
        &mut self,
        address: String,
        source: Option<PairSource>,
        work: impl FnOnce(Option<String>, Cancellation) -> Result<Reply> + Send + 'static,
    ) -> Result<()> {
        if self.pending.is_some() {
            return Err("Already busy".into());
        }
        let pin = source.is_some().then(generate_pin).transpose()?;
        let prompt = pin.as_ref().map(|code| (address, code.clone()));
        let message = if source.is_some() {
            "Checking host before pairing...    B  Cancel"
        } else {
            "Verifying host certificate...    B  Cancel"
        };
        self.start(message, move |cancel| work(pin, cancel))?;
        self.pending.as_mut().unwrap().pairing = prompt;
        if let Some(source) = source {
            self.pairing_count = self.pairing_count.wrapping_add(1);
            self.pair_event(format!("source={source:?}"));
        }
        Ok(())
    }

    fn pair_event(&mut self, summary: String) {
        if self.pairing_events.len() == 8 {
            self.pairing_events.pop_front();
        }
        self.pairing_events
            .push_back(format!("Pairing attempt {} {summary}", self.pairing_count));
    }

    /// Only counters and fixed, app-owned labels may reach the diagnostic log.
    pub fn pairing_events(&mut self) -> impl Iterator<Item = String> + '_ {
        self.pairing_events.drain(..)
    }

    /// The code is empty once the server replies and verification begins.
    pub fn pairing(&self) -> Option<(&str, &str)> {
        let pending = self.pending.as_ref().filter(|p| !p.cancel.cancelled())?;
        if !pending.cancel.requesting_pin() {
            return None;
        }
        let (address, pin) = pending.pairing.as_ref()?;
        Some((address, if pending.cancel.verifying() { "" } else { pin }))
    }

    #[cfg(all(feature = "switch-usb-probe", target_os = "horizon"))]
    pub(crate) fn add_usb(&mut self) -> Result<()> {
        let candidate = crate::usb::candidate().ok_or("USB disconnected")?;
        self.library.mesh.routes().validate_candidate(&candidate)?;
        self.add(AddInput::Selected(candidate))
    }

    fn add(&mut self, input: AddInput) -> Result<()> {
        let routes = self.library.mesh.routes();
        let saved = self.library.hosts.clone();
        let home = self.library.home().to_owned();
        let pairing_name = self.library.settings.global.pairing_name.clone();
        let retry = input.clone();
        self.start_host_check(move |cancel| {
            let manual;
            let candidate = match &input {
                AddInput::Selected(c) => Some(c),
                AddInput::Typed(list) if list.len() == 1 => {
                    manual = routes.manual(list[0].clone())?;
                    Some(&manual)
                }
                _ => None,
            };
            if let Some(candidate) = candidate {
                if let Some(review) = routes.selected_route(candidate, &saved, &home)? {
                    return Ok(Reply::RouteVerified(Box::new(review.verify(None, cancel)?)));
                }
            }
            let addition = routes.check_add(input, &saved, &home, &cancel, pairing_name)?;
            if let Some(verified) = addition.verified_alternate(&saved, &home, &cancel)? {
                return Ok(Reply::Found(verified));
            }
            Ok(Reply::CheckAdd(Box::new(addition)))
        })?;
        self.pending.as_mut().unwrap().retry = Some(Retry::Add(retry));
        Ok(())
    }

    pub fn set_discovery(&mut self, discovery: Discovery) {
        self.discovery = Some(discovery);
    }

    fn discover(&mut self) -> Result<()> {
        if self.pending.is_some() {
            return Err("Already busy".into());
        }
        self.browser.end_auto_scan();
        // An explicit refresh can take over the same live query and expose Cancel.
        self.pending = Some(
            if self
                .auto_scan
                .as_ref()
                .is_some_and(|p| !p.cancel.cancelled())
            {
                self.auto_scan.take().unwrap()
            } else {
                self.discovery_job()?
            },
        );
        self.message = "Discovering hosts...    B  Cancel".into();
        Ok(())
    }

    fn discovery_job(&self) -> Result<Pending> {
        let discovery = self.discovery;
        let network = self.network;
        let routes = self.library.mesh.routes();
        if discovery.is_none() && network.is_none() && routes.candidates(vec![])?.is_empty() {
            return Err("Connect to a network to discover hosts".into());
        }
        #[cfg(any(test, target_os = "horizon"))]
        crate::app_lifecycle::watch_link(&self.link);
        Pending::spawn(self.link.token(), move |cancel| {
            cancel.check()?;
            let subnets = routes.subnets()?;
            if let Some(search) = discovery {
                cancel.check()?;
                let lan = match search(&cancel) {
                    Ok(found) => found,
                    Err(e) if subnets.is_empty() && routes.candidates(vec![])?.is_empty() => {
                        return Err(e)
                    }
                    Err(_) => vec![],
                };
                cancel.check()?;
                return Ok(Reply::Discovered(routes.candidates(lan)?, subnets));
            }
            let candidates = match routes.discover(network, &cancel) {
                Ok(candidates) => candidates,
                Err(_) if !subnets.is_empty() => {
                    cancel.check()?;
                    routes.candidates(vec![])?
                }
                Err(error) => return Err(error),
            };
            Ok(Reply::Discovered(candidates, subnets))
        })
    }

    fn poll_discovery(&mut self) -> bool {
        let Some(scan) = &self.auto_scan else {
            return false;
        };
        // Keep completed results around until a manual Add succeeds or
        // fails. A failed address must not swallow this visit's only scan.
        if self.pending.is_some() || !scan.task.is_finished() {
            return false;
        }
        #[cfg(target_os = "horizon")]
        crate::switch::update_network(self);
        let scan = self.auto_scan.take().unwrap();
        let result = scan.task.join();
        if scan.cancel.cancelled() || self.browser.page() != artemis_host_ui::Page::Discovery {
            return true;
        }
        self.browser.end_auto_scan();
        match result {
            Ok(Ok(Reply::Discovered(candidates, subnets))) => {
                self.browser.update_discovery(candidates, subnets);
            }
            Ok(Err(e)) if self.message.is_empty() => self.error(&e.to_string()),
            _ => {}
        }
        true
    }

    fn require_host_network(&self, index: usize) -> Result<()> {
        // Some frontends don't report link state. Let them try the host.
        if !self.network_sampled || self.network.is_some() {
            return Ok(());
        }
        // Keep USB-only diagnostics. A saved cable address on a mixed
        // host should bypass the network check only while that link is live.
        let endpoints = &self.library.hosts.list()[index].endpoints;
        if endpoints
            .iter()
            .all(|e| artemis_discovery::usb_hint(&e.address))
        {
            return Ok(());
        }
        #[cfg(feature = "switch-usb-probe")]
        if let Some(link) = crate::usb::active() {
            if endpoints.iter().any(|e| {
                e.address.parse().is_ok_and(|address| {
                    crate::usb::resolve(&address, Some(link)).is_ok_and(|v| v.is_some())
                })
            }) {
                return Ok(());
            }
        }
        Err("No network connection. Connect to Wi-Fi or Ethernet and try again.".into())
    }

    fn check_host(&mut self, index: usize, passive: bool) -> Result<()> {
        let target = self.library.target(index)?;
        let vpn_wait = self.library.mesh.pending() && !target.has_lan();
        if self.browser.host_index() == index {
            self.browser
                .set_unpaired(matches!(target.has_pin(), Ok(false)));
        }
        if passive && (self.network.is_none() || vpn_wait || !target.passive()) {
            return Ok(());
        }
        self.require_host_network(index)?;
        self.browser.clear_status();
        let check = target.clone();
        self.start_host_check(move |cancel| {
            let result = if passive {
                check.check_host(&cancel)
            } else {
                check.check_selected_host(&cancel)
            };
            Ok(Reply::Checked(index, result?))
        })?;
        self.watched = Some((index, target));
        Ok(())
    }

    fn wake(&mut self, index: usize) -> Result<()> {
        let host = self.library.hosts.list().get(index).ok_or("Unknown host")?;
        let settings = self
            .wol
            .as_ref()
            .ok_or("Cannot read Wake-on-LAN settings")?
            .get(host.profile_key(""));
        let plan = self.library.wake_plan(index, settings)?;
        let broadcast =
            self.network
                .map_or(Broadcast::Limited, |(address, mask)| Broadcast::Subnet {
                    address,
                    mask,
                });
        let target = self.library.target(index)?;
        self.browser.clear_status();
        let check = target.clone();
        self.start("Sending wake packets...    B  Cancel", move |cancel| {
            Ok(Reply::Checked(
                index,
                plan.wake(&check, broadcast, &cancel)?,
            ))
        })?;
        self.watched = Some((index, target));
        Ok(())
    }

    fn verify_connect_route(&mut self, review: crate::hosts::RouteReview) -> Result<()> {
        review.check_selection(&self.library)?;
        let index = review.host;
        let identity = self.library.hosts.list()[index].credential_id();
        self.authenticate(
            review.address().to_owned(),
            review.pair().then_some(PairSource::Route),
            move |pin, cancel| {
                Ok(Reply::RouteConnected(Box::new(
                    review.verify(pin.as_deref(), cancel)?,
                )))
            },
        )?;
        self.pending.as_mut().unwrap().retry = Some(Retry::Connect(index, identity));
        Ok(())
    }

    fn connect(&mut self, index: usize, renew: bool) -> Result<()> {
        if cfg!(all(target_os = "horizon", not(feature = "switch-tls"))) {
            return Err("This build needs switch-tls for pairing and apps".into());
        }
        let target = self.library.target(index)?;
        self.require_host_network(index)?;
        if !renew && target.has_pin()? {
            self.open_apps(index, Reload::Other, true)?;
            let identity = self.library.hosts.list()[index].credential_id();
            self.pending.as_mut().unwrap().retry = Some(Retry::Connect(index, identity));
            return Ok(());
        }
        let snapshot = target.clone();
        self.authenticate(
            target.pairing_address().to_owned(),
            Some(if renew {
                PairSource::Renew
            } else {
                PairSource::Connect
            }),
            move |pin, cancel| match target.stage_pair(
                pin.as_deref().ok_or("Missing PIN")?,
                cancel,
                renew,
            ) {
                Ok(pin) => Ok(Reply::Paired(index, Box::new(pin))),
                Err(error) if !renew => match target.pending_review(index, error.as_ref())? {
                    Some(review) => Ok(Reply::RouteReview(Box::new(review))),
                    None => Err(error),
                },
                Err(error) => Err(error),
            },
        )?;
        if !renew {
            self.pending.as_mut().unwrap().retry = Some(Retry::Connect(
                index,
                self.library.hosts.list()[index].credential_id(),
            ));
        }
        self.watched = Some((index, snapshot));
        Ok(())
    }

    fn load_apps(&mut self, index: usize) -> Result<()> {
        self.request_apps(index, Reload::Other)
    }

    fn request_apps(&mut self, index: usize, reload: Reload) -> Result<()> {
        self.open_apps(index, reload, false)
    }

    fn open_apps(&mut self, index: usize, reload: Reload, interactive: bool) -> Result<()> {
        let status = if matches!(reload, Reload::Manual) {
            // Back still belongs to the current tab or confirmation.
            "Loading applications..."
        } else {
            if matches!(reload, Reload::Required | Reload::Wake) {
                self.art.pause();
            } else {
                self.art.clear();
            }
            "Loading applications...    B  Cancel"
        };
        let target = self.library.target(index)?;
        let snapshot = target.clone();
        self.start(status, move |cancel| {
            match target.open_apps(&cancel, interactive) {
                Ok(apps) => Ok(Reply::Apps(index, Box::new(apps))),
                Err(error) => match target.pending_review(index, error.as_ref())? {
                    Some(review) => Ok(Reply::RouteReview(Box::new(review))),
                    None => Err(error),
                },
            }
        })?;
        if let Some(pending) = &mut self.pending {
            pending.reload = reload;
        }
        self.watched = Some((index, snapshot));
        Ok(())
    }

    /// Keep the grid visible after playback. A required refresh blocks app
    /// commands until the host supplies a fresh list, unlike a manual refresh.
    pub fn refresh(&mut self) -> Result<()> {
        if self.stream_error.is_none() && !self.stale() && self.apps.is_some() {
            let index = self.browser.host_index();
            self.clear_connection_test();
            if let Err(error) = self
                .check_worker_available()
                .and_then(|()| self.request_apps(index, Reload::Required))
            {
                self.discard_apps();
                return Err(error);
            }
        }
        Ok(())
    }

    fn discard_apps(&mut self) {
        self.clear_connection_test();
        self.browser.saved(self.browser.host_index());
        self.art.clear();
        self.apps = None;
        self.watched = None;
        self.relaunch = None;
    }

    fn quit(&mut self, index: usize, app_id: i32) -> Result<()> {
        let info = self.apps.as_ref().ok_or("Not connected")?.host.info();
        if app_id <= 0 || app_id != info.current_game {
            return Err("Running application changed".into());
        }
        let uuid = info.current_game_uuid.clone();
        self.checked_quit(index, app_id, uuid)
    }

    /// Only after the media worker joined successfully. Never use an ID-less
    /// cancel request against a stale, pre-launch application list.
    pub fn quit_after_stream(&mut self, app_id: i32, uuid: String) -> Result<()> {
        if self.stale() || self.apps.is_none() || app_id <= 0 {
            return Err("No stream to quit".into());
        }
        let result = self.checked_quit(self.browser.host_index(), app_id, uuid);
        // A changed app may already have started a required refresh.
        if result.is_err() && self.pending.is_none() {
            self.discard_apps();
        }
        result
    }

    fn checked_quit(&mut self, index: usize, app_id: i32, uuid: String) -> Result<()> {
        let apps = self.apps.as_ref().ok_or("Not connected")?;
        let Some(app) = App::unique(&apps.apps, app_id).cloned() else {
            self.refresh()?;
            return Err("Running app changed. Check Applications.".into());
        };
        let target = self.library.target(index)?;
        self.check_worker_available()?;
        self.start("Checking the running app...    B  Cancel", move |cancel| {
            // Cancel requests have no app ID. Recheck over the pinned channel
            // immediately before sending, not just against the cached model.
            let result = target.connect_cancellable(&cancel).and_then(|mut host| {
                if !host.running_matches(&app) || host.info().current_game_uuid != uuid {
                    return Err("Running app changed. Check Applications.".into());
                }
                // A host may recycle an ID without publishing a session UUID.
                // Confirm the unique title and app UUID, then read the running
                // session once more before issuing the unqualified /cancel.
                host.revalidate_launch(app_id, Some(&app), None, &cancel)?;
                cancel.commit_quit()?;
                host.cancel()
            });
            Ok(Reply::Quit(result))
        })?;
        self.pending.as_mut().unwrap().quit_check = true;
        self.art.pause();
        Ok(())
    }

    pub fn error(&mut self, err: &str) {
        self.message = err
            .chars()
            .filter(|c| !c.is_control())
            .map(|c| if c.is_ascii() { c } else { '?' })
            .take(74)
            .collect();
    }

    fn clear_connection_test(&mut self) {
        self.connection_test = None;
        self.next_stream_bitrate = None;
    }

    fn expire_connection(&mut self) {
        if let Some(pending) = &self.pending {
            pending.cancel.cancel();
        }
        self.watched = None;
        self.shortcut = None;
        self.relaunch = None;
        self.clear_connection_test();
        if self.wake_host.is_some() {
            self.art.pause();
        } else {
            self.art.clear();
        }
        self.apps = None;
        self.action = None;
        self.text = None;
        let index = self
            .browser
            .host_index()
            .min(self.library.hosts.list().len().saturating_sub(1));
        self.browser.saved(index);
        self.message = "Connection closed.".into();
    }

    fn stale(&mut self) -> bool {
        if std::mem::take(&mut self.network_invalidated) {
            return true;
        }
        if self
            .watched
            .as_ref()
            .is_some_and(|(index, target)| !target.current(&self.library, *index))
        {
            self.expire_connection();
            return true;
        }
        false
    }

    #[cfg(any(test, target_os = "horizon"))]
    pub(crate) fn on_wake(&mut self) {
        self.wake_link = true;
        self.remember_wake_host();
        self.link.retire();
        if let Some(scan) = &self.auto_scan {
            scan.cancel.cancel();
        }
        self.browser.interrupt();
        self.exit_prompt = false;
        self.route_review = None;
        self.forgotten = None;
        self.retry = None;
        self.stream_error = None;
        self.launched = None;
        self.profile_action = None;
        self.settings_tab = None;
        if self.pending.is_some()
            || self.auto_scan.is_some()
            || self.shortcut.is_some()
            || self.apps.is_some()
            || self.watched.is_some()
            || self.text.is_some()
            || self.browser.page() == artemis_host_ui::Page::Discovery
        {
            self.expire_connection();
        }
        self.action = None;
        self.relaunch = None;
        self.message.clear();
        if self.wake_host.is_some() {
            self.message = "Waiting for Wi-Fi...    B  Cancel".into();
        }
    }

    #[cfg(any(test, target_os = "horizon"))]
    pub(crate) fn prepare_destination(&mut self) {
        // A sidebar selection made after wake supersedes the old connection.
        // Consume the old wake before creating any work for that selection.
        if crate::app_lifecycle::take_wake() {
            self.on_wake();
            self.wake_input(artemis_display::Action::Back, None);
        }
    }

    #[cfg(any(test, target_os = "horizon"))]
    pub(crate) fn reconnecting(&self) -> bool {
        self.wake_host.is_some()
    }

    pub fn poll(&mut self) -> bool {
        if self.stale() || self.retire_check() || self.poll_discovery() {
            return true;
        }
        if self.pending.is_none() {
            if self.wake_host.is_some() {
                return self.reconnect_after_wake(std::time::Instant::now());
            }
            if let Some(intent) = &self.shortcut {
                let ready = !self.library.mesh.pending()
                    || self
                        .library
                        .target(intent.host())
                        .is_ok_and(|t| t.has_lan());
                if ready {
                    if !intent.current(&self.library.hosts) {
                        self.shortcut = None;
                        self.message = "Host, app or profile changed. Please choose again.".into();
                        return true;
                    }
                    if let Err(error) = self.load_apps(intent.host()) {
                        self.shortcut = None;
                        self.error(&error.to_string());
                    }
                    return true;
                }
            }
            return false;
        }
        let Some(worker) = self.pending.as_mut() else {
            return false;
        };
        if !worker.task.is_finished() {
            if worker.quit_check && worker.cancel.committed() && self.message.contains("B  Cancel")
            {
                self.message = "Quitting application...".into();
                return true;
            }
            if worker.pairing.is_some()
                && worker.started.elapsed() >= std::time::Duration::from_secs(120)
                && worker.cancel.cancel()
            {
                self.message = "Pairing timed out. Closing connection...".into();
                return true;
            }
            if worker.pairing.is_some()
                && !worker.cancel.cancelled()
                && worker.cancel.requesting_pin()
                && !self.message.is_empty()
            {
                self.message.clear();
                return true;
            }
            if worker.cancel.verifying() {
                if let Some((_, pin)) = &mut worker.pairing {
                    if !pin.is_empty() {
                        pin.clear();
                        return true;
                    }
                }
            }
            if let Some(progress) = &worker.connection_progress {
                if !worker.cancel.cancelled() {
                    let next = connection_test::progress_message(progress);
                    if self.message != next {
                        self.message = next;
                        return true;
                    }
                }
            }
            return false;
        }
        // A fast operation can finish between the platform's periodic polls.
        // Read the live interface before consuming any new route or pin.
        #[cfg(target_os = "horizon")]
        if !self.reconnecting() {
            crate::switch::update_network(self);
        }
        let pending = self.pending.take().unwrap();
        let result = pending
            .task
            .join()
            .unwrap_or_else(|_| Err("Network worker stopped".into()));
        if let Some(start) = pending.host_check {
            let state = if pending.cancel.cancelled() {
                "cancelled"
            } else if result.is_err() {
                "failed"
            } else {
                "completed"
            };
            self.pair_event(format!(
                "PC check {state} last_stage={} elapsed_ms={}",
                pending.cancel.progress.host_stage(),
                start.elapsed().as_millis()
            ));
        }
        let pairing = pending.pairing.is_some();
        if pairing {
            let state = if pending.cancel.stale_link() {
                "network changed"
            } else if pending.cancel.cancelled() {
                "cancelled"
            } else if result.is_err() {
                "failed"
            } else {
                "saving"
            };
            self.pair_event(format!(
                "{} result={state}",
                pending.cancel.progress.summary()
            ));
        }
        if pending.cancel.stale_link() {
            // Even an exchange that won the Back/cancel race belongs to the
            // previous network. Do not save, reopen Apps, or follow up Quit.
            self.network_invalidated = false;
            return true;
        }
        if matches!(pending.reload, Reload::Wake) {
            if !pending.cancel.cancelled() {
                self.finish_wake(result);
            }
            return true;
        }
        if matches!(pending.reload, Reload::Retired) {
            // A reply begun before the stream failed cannot describe the
            // session now. Reap it even while the dialog has focus.
            if let Err(error) = self.refresh() {
                self.error(&error.to_string());
            }
            return true;
        }
        self.message.clear();
        if pending.cancel.cancelled() || result.is_err() {
            self.shortcut = None;
            if !matches!(pending.reload, Reload::Other) {
                // Do not accept launch/quit from an obsolete list after a failed refresh.
                self.discard_apps();
            }
        }
        // A quit that reached the server cannot be undone by pressing B.
        if pending.cancel.cancelled() && !matches!(result, Ok(Reply::Quit(_))) {
            if self.apps.is_none() {
                self.watched = None;
            }
            return true;
        }
        let saving = pairing && result.is_ok();
        if let Err(err) = result.and_then(|reply| match pending.reload {
            Reload::Queued(effect) => self.after_reload(reply, *effect),
            _ => self.apply(reply),
        }) {
            if saving {
                self.pair_event("local completion failed".into());
            }
            let reason = match err.downcast_ref::<artemis_transport::Error>() {
                Some(artemis_transport::Error::Connection | artemis_transport::Error::Timeout)
                    if pending.retry.is_some() =>
                {
                    if pending.cancel.requesting_pin() {
                        "Pairing interrupted. Check Sunshine on the PC and retry.".to_owned()
                    } else {
                        "PC did not respond. Check Sunshine and the network, then retry.".to_owned()
                    }
                }
                _ => err.to_string(),
            };
            self.error(&reason);
            if let Some(input) = pending.retry {
                self.retry = Some(input);
                self.stream_error = Some(std::mem::take(&mut self.message));
            }
        } else if let Some(next) = self.pending.as_mut().filter(|_| pending.retry.is_some()) {
            // Carry only the original host selection, never a PIN or lease.
            next.retry = pending.retry;
        } else if saving {
            self.pair_event("saved".into());
        } else if let Some(notice) = pending.notice {
            self.error(&notice);
        }
        if self.apps.is_none() && self.pending.is_none() {
            self.watched = None;
        }
        true
    }

    fn apply(&mut self, reply: Reply) -> Result<()> {
        match reply {
            Reply::Found(host) => {
                self.browser.saved(self.library.remember(host)?);
                self.message = "Host address saved. Choose Connect to open apps.".into();
            }
            Reply::CheckAdd(addition) => {
                let saved = addition.target.has_pin()?;
                if saved {
                    self.pairing_count = self.pairing_count.wrapping_add(1);
                    self.pair_event("source=Add stage=checking saved certificate".into());
                }
                self.authenticate(
                    addition.target.pairing_address().to_owned(),
                    (!saved).then_some(PairSource::Add),
                    move |pin, cancel| {
                        Ok(match addition.authenticate(pin, cancel)? {
                            AddOutcome::Host(host) => Reply::Found(host),
                            AddOutcome::Paired(host, pin) => Reply::PairAdded(host, pin),
                            AddOutcome::Review(review) => Reply::Forgotten(review),
                        })
                    },
                )?;
            }
            Reply::Forgotten(review) => {
                review.check(&self.library)?;
                if !self.browser.review_forgotten(review.address()) {
                    return Err("Please add the host again.".into());
                }
                self.forgotten = Some(review);
                self.message = "Could not verify host".into();
            }
            Reply::Recovered(recovered) => {
                self.browser.saved(recovered.save(&mut self.library)?);
                self.message = "Host address saved. Choose Connect to open apps.".into();
            }
            Reply::Discovered(candidates, subnets) => {
                self.browser.discovered_with_subnets(candidates, subnets)
            }
            Reply::Checked(index, status) => {
                self.message = status.label().into();
                self.browser
                    .checked(model(&self.library, None, self.wol.as_ref()), index, status);
            }
            Reply::PairAdded(host, pin) => {
                pin.save()?;
                self.apply(Reply::Found(host))?;
            }
            Reply::Paired(index, pin) => {
                if !self
                    .watched
                    .as_ref()
                    .is_some_and(|(i, target)| *i == index && target.current(&self.library, index))
                {
                    return Err("Host no longer available.".into());
                }
                pin.save()?;
                self.load_apps(index)?;
            }
            Reply::Alternate(verified, i, action) => {
                verified.save_alternate(&mut self.library, i, action)?;
                self.browser.clear_status();
                self.message = "Verified VPN address saved.".into();
            }
            Reply::RouteConnected(verified) => {
                let index = verified.save(&mut self.library)?;
                self.load_apps(index)?;
            }
            Reply::RouteReview(review) => {
                if self.browser.host_index() != review.host {
                    return Err("Saved host changed. Select it again.".into());
                }
                if !review.changed_peer()? {
                    return self.verify_connect_route(*review);
                }
                review.check_selection(&self.library)?;
                if !self.browser.review_route(
                    model(&self.library, None, self.wol.as_ref()),
                    review.endpoint,
                    review.provider(),
                    review.pair(),
                ) {
                    return Err("Review the saved host again".into());
                }
                self.route_review = Some(review);
            }
            Reply::RouteVerified(verified) => {
                self.browser.saved(verified.save(&mut self.library)?);
                self.message = "Verified VPN route saved. Choose Connect to open apps.".into();
            }
            Reply::Apps(index, apps) => {
                let link = self.shortcut.take();
                let favorite = link.as_ref().is_some_and(|l| l.is_favorite());
                let launch = link.and_then(|link| {
                    link.launch(&self.library.hosts, index, apps.host.info(), &apps.apps)
                });
                if favorite && launch.is_none() {
                    self.message = "Favorite unavailable or host busy. Check Applications.".into();
                    return Ok(());
                }
                if self.apps.is_none() {
                    self.clear_connection_test();
                    self.browser.connected(index);
                } else if self.apps.as_ref().is_some_and(|prev| {
                    prev.host.address() != apps.host.address()
                        || prev.host.stream_address() != apps.host.stream_address()
                        || prev.host.route() != apps.host.route()
                }) {
                    self.clear_connection_test();
                }
                self.apps = Some(apps);
                if let Some(action) = launch {
                    self.dispatch(Effect::Launch(action))?;
                } else if let Some(last) = self.relaunch.take() {
                    self.launch_again(index, last)?;
                }
            }
            Reply::ConnectionTest(outcome) => {
                let still_matches = self.apps.as_ref().is_some_and(|apps| {
                    outcome.host_index == self.host_index()
                        && apps.host.address().to_string() == outcome.address
                        && apps.host.stream_address() == outcome.stream_address
                        && apps.host.route() == outcome.route
                        && self
                            .library
                            .hosts
                            .list()
                            .get(outcome.host_index)
                            .is_some_and(|h| h.credential_id() == outcome.credential_id)
                });
                if !still_matches {
                    return Ok(());
                }
                let host_name = self
                    .library
                    .hosts
                    .list()
                    .get(outcome.host_index)
                    .map(|h| {
                        if h.hostname.trim().is_empty() {
                            artemis_host_ui::address_name(h.preferred_address()).to_owned()
                        } else {
                            h.hostname.clone()
                        }
                    })
                    .unwrap_or_default();
                self.art.clear();
                self.connection_test = Some(ConnectionTestScreen::new(*outcome, host_name));
            }
            Reply::Quit(result) => {
                // A failed /cancel may mean the host already deleted the app.
                // Retain search and focus only when a new list arrives.
                self.refresh()?;
                if let Some(pending) = &mut self.pending {
                    pending.notice = result.err().map(|e| e.to_string());
                }
            }
        }
        Ok(())
    }

    #[cfg(all(target_os = "horizon", feature = "switch-media"))]
    #[cfg(feature = "switch-private-tests")]
    pub(crate) fn test_profile(&self, index: usize, apps: &Applications) -> Result<Profile> {
        let host = self.library.hosts.list().get(index).ok_or("Unknown host")?;
        let key = model(&self.library, Some(apps), None).profile_key(host);
        Ok(self
            .library
            .settings
            .effective_profile(&self.library.profiles, key))
    }

    pub(crate) fn profile_key(&self, index: usize) -> Result<&str> {
        let host = self.library.hosts.list().get(index).ok_or("Unknown host")?;
        if let Some(apps) = self.apps.as_deref() {
            // Profile lookup must use the authenticated serverinfo from this
            // very application list, including when a backup route succeeded.
            if index != self.host_index()
                || !apps.host.info().paired
                || !host.connection_addresses().iter().any(|saved| {
                    saved.parse::<crate::address::Address>().is_ok_and(|a| {
                        a.host().eq_ignore_ascii_case(apps.host.address().host())
                            && a.http_port() == apps.host.address().http_port()
                    })
                })
            {
                return Err("Connected host changed. Please choose again.".into());
            }
        }
        Ok(model(&self.library, self.apps.as_deref(), None).profile_key(host))
    }

    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    pub(crate) fn live_settings(
        &self,
        connected: &Connected<Desktop>,
        profile: &Profile,
    ) -> Result<crate::live_settings::LiveSettings> {
        let apps = self.apps.as_ref().ok_or("Not connected")?;
        if connected.address() != apps.host.address()
            || connected.info().mac != apps.host.info().mac
        {
            return Err("Connected host changed. Please choose again.".into());
        }
        let key = self.profile_key(self.host_index())?;
        crate::live_settings::LiveSettings::for_launch(&self.library, key, profile)
    }

    fn start_connection_test(&mut self, index: usize) -> Result<()> {
        self.clear_connection_test();
        self.art.clear();
        let apps = self.apps.as_ref().ok_or("Not connected")?;
        let host = self.library.hosts.list().get(index).ok_or("Unknown host")?;
        let credential_id = host.credential_id();
        let profile_key = self.profile_key(index)?.to_owned();
        let profile = self
            .library
            .settings
            .effective_profile(&self.library.profiles, &profile_key);
        let configured_kbps = u32::try_from(profile.bitrate_kbps).unwrap_or(0);
        let profile_id = profile.id;
        let connected = apps.host.clone();
        let address = connected.address().to_string();
        let stream_address = connected.stream_address().to_owned();
        let route = connected.route();
        let progress = std::sync::Arc::new(crate::control::ConnectionTestProgress::new());
        let worker_progress = progress.clone();
        let message = connection_test::progress_message(&progress);
        self.start(message, move |cancel| {
            let result =
                connected.run_connection_test(configured_kbps, &cancel, Some(&worker_progress))?;
            Ok(Reply::ConnectionTest(Box::new(ConnectionTestOutcome {
                host_index: index,
                credential_id,
                address,
                stream_address,
                route,
                profile_key,
                profile_id,
                result,
            })))
        })?;
        if let Some(pending) = self.pending.as_mut() {
            pending.connection_progress = Some(progress);
        }
        Ok(())
    }

    fn handle_connection_test_effect(&mut self, effect: Option<ScreenEffect>) -> Result<bool> {
        match effect {
            None => {}
            Some(ScreenEffect::Back) => {
                self.connection_test = None;
            }
            Some(ScreenEffect::Retest) => {
                let host = self
                    .connection_test
                    .as_ref()
                    .map_or(self.host_index(), ConnectionTestScreen::host_index);
                self.start_connection_test(host)?;
            }
            Some(ScreenEffect::Apply(bitrate_override)) => {
                let mbps = artemis_host::connection_test::format_kbps_as_mbps(
                    bitrate_override.suggested_kbps,
                );
                self.next_stream_bitrate = Some(bitrate_override);
                self.connection_test = None;
                self.message = format!("Next stream: {mbps} Mbps (saved settings unchanged)");
            }
        }
        Ok(true)
    }

    fn profile(&mut self, index: usize, action: ProfileAction) -> Result<()> {
        let key = self.profile_key(index)?;
        match action {
            ProfileAction::Rename | ProfileAction::Delete => {
                let profile = self
                    .library
                    .profiles
                    .selected_for_host(key)
                    .ok_or("Select a profile first")?;
                let id = profile.id.clone();
                if action == ProfileAction::Rename {
                    self.keyboard(Text::Profile(id), "Rename profile", profile.name.clone());
                } else {
                    self.library.delete_profile(&id)?;
                }
            }
            action => {
                self.profile_action = Some(action);
                self.action = Some(Action::Preferences { host: Some(index) });
            }
        }
        Ok(())
    }

    pub fn page(&self) -> artemis_display::Page {
        if let Some(page) = self.wake_page() {
            return page;
        }
        let profile = &self.library.settings.stream;
        let mut page = if let Some(screen) = &self.connection_test {
            let mut page = screen.page(self.catalog().as_deref());
            page.theme = self.library.settings.global.theme;
            page.footer_swaps = [profile.swap_ui_ab, profile.swap_ui_xy];
            page
        } else {
            let snapshot = model(&self.library, self.apps.as_deref(), self.wol.as_ref());
            let mut page = self.browser.display(snapshot, &self.message);
            page.theme = self.library.settings.global.theme;
            page.tab_focus = self.browser.tab_focus();
            page.footer_swaps = [profile.swap_ui_ab, profile.swap_ui_xy];
            if let Some(catalog) = self.catalog() {
                crate::localized::host(&catalog, &self.browser, snapshot, &mut page);
                if let Some(details) =
                    integration::details(&self.browser, snapshot, &catalog, false)
                {
                    details.append_to(&mut page);
                }
            }
            page
        };
        if let Some(dialog) = self.stream_dialog(false) {
            page.tab_focus = None;
            page.confirmation = Some(dialog);
            page.footer.clear();
        } else if let Some((address, pin)) = self.pairing() {
            let catalog = self.catalog();
            let instruction = match (catalog.as_deref(), pin.is_empty()) {
                (Some(c), true) => c.frontend("Verifying host certificate...").to_owned(),
                (Some(c), false) => format!(
                    "{}PIN{}",
                    c.get("add_host/pair_prefix"),
                    c.get("add_host/pair_postfix")
                )
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" "),
                (None, true) => "Verifying host certificate...".into(),
                (None, false) => "Enter the PIN on your host device".into(),
            };
            page.tab_focus = None;
            page.confirmation = None;
            page.footer.clear();
            page.pairing = Some(artemis_display::Pairing {
                host: artemis_host_ui::address_name(address).to_owned(),
                instruction,
                pin: pin.to_owned(),
                cancel: catalog
                    .as_deref()
                    .map_or("Cancel", |c| c.frontend("Cancel"))
                    .into(),
                back: if profile.swap_ui_ab { 'A' } else { 'B' },
            });
        }
        if self.exit_prompt {
            page.confirmation = Some(artemis_display::Confirmation {
                message: if self.apps.is_some() {
                    "Exit AriaNX?\nKeep the PC session running."
                } else {
                    "Exit AriaNX?"
                }
                .into(),
                cancel: "B  Cancel".into(),
                accept: "A  Exit AriaNX".into(),
            });
            page.footer.clear();
            page.tab_focus = None;
        }
        page
    }

    /// Event-driven frontends can block on user input when all jobs are idle.
    pub fn needs_poll(&self) -> bool {
        self.pending.is_some()
            || self.wake_host.is_some()
            || self.auto_scan.is_some()
            || self.shortcut.is_some()
            || self.network_invalidated
            || self.art.pending()
    }

    pub fn poll_art(&mut self) -> bool {
        self.art.poll()
    }

    pub fn graphical_page(&mut self) -> artemis_display::Page {
        // Only inspect the automatically selected saved host on first launch.
        // Repaints, completed Adds and shortcut returns must not start a job.
        if self.wake_host.is_some() {
            return self.page();
        }
        let startup = std::mem::take(&mut self.first_graphical_frame);
        if self.pending.is_none() && self.shortcut.is_none() && self.stream_error.is_none() {
            let mesh = artemis_ui::Page::available(self.library.mesh.capabilities())
                .any(|p| p == artemis_ui::Page::Mesh);
            self.browser
                .show_benchmarks(cfg!(any(test, target_os = "horizon")));
            self.browser.prepare_switch_with_options(
                model(&self.library, self.apps.as_deref(), self.wol.as_ref()),
                mesh,
                cfg!(all(
                    feature = "switch-usb-probe",
                    any(test, target_os = "horizon")
                )),
                self.library.settings.global.show_developer_options,
            );
            let can_scan = self.network.is_some() || self.discovery.is_some();
            #[cfg(feature = "switch-usb-probe")]
            let can_scan = can_scan || crate::usb::active().is_some();
            if self.auto_scan.is_none()
                && self.action.is_none()
                && self.text.is_none()
                && can_scan
                && !self.library.mesh.pending()
                && self.browser.begin_auto_scan()
            {
                match self.discovery_job() {
                    Ok(scan) => self.auto_scan = Some(scan),
                    Err(e) => {
                        self.browser.end_auto_scan();
                        self.error(&e.to_string());
                    }
                }
            }
            if startup
                && self.browser.page() == artemis_host_ui::Page::HostOptions
                && self.action.is_none()
                && self.text.is_none()
                && self.message.is_empty()
            {
                if let Err(error) = self.check_host(self.browser.host_index(), true) {
                    self.error(&error.to_string());
                }
            }
        }
        let mut page = self.page();
        if self.stream_error.is_some()
            || self.connection_test.is_some()
            || self
                .pending
                .as_ref()
                .is_some_and(|p| p.connection_progress.is_some())
        {
            return page;
        }
        if let (Some(apps), Some(host)) = (
            self.apps.as_deref(),
            self.library.hosts.list().get(self.browser.host_index()),
        ) {
            let rows = self
                .browser
                .grid_apps(model(&self.library, Some(apps), self.wol.as_ref()));
            if self
                .pending
                .as_ref()
                .is_some_and(|p| matches!(p.reload, Reload::Required) || p.quit_check)
            {
                self.art.show_cached(&mut page, &host.credential_id(), rows);
            } else {
                self.art
                    .populate(&mut page, &host.credential_id(), &apps.host, rows);
            }
        } else if self.browser.page() == artemis_host_ui::Page::Favorites {
            self.art.favorites(&mut page, &self.library.hosts);
        } else {
            self.art.clear();
        }
        page
    }

    /// Physical face swaps apply only to pad input. Touch actions are logical.
    pub fn buttons(&self, mut keys: u64) -> u64 {
        let profile = &self.library.settings.stream;
        for (low, enabled) in [(1, profile.swap_ui_ab), (4, profile.swap_ui_xy)] {
            if enabled && (keys & low != 0) != (keys & (low << 1) != 0) {
                keys ^= low | (low << 1);
            }
        }
        keys
    }

    pub fn touch(&mut self, action: artemis_display::Action) -> Result<bool> {
        use artemis_display::Action;
        if let Action::Buttons(keys) = action {
            if self.wake_host.is_some() {
                return self.input(keys);
            }
        }
        if self.wake_input(action, None) {
            return Ok(true);
        }
        if self.exit_prompt || self.stream_error.is_some() {
            return self.input(match action {
                Action::Confirm => artemis_host_ui::keys::A,
                Action::Back => B,
                Action::Buttons(keys) => keys,
                _ => 0,
            });
        }
        if self.stale() {
            return Ok(true);
        }
        if let Action::Buttons(keys) = action {
            return self.input(keys);
        }
        if self
            .pending
            .as_ref()
            .is_some_and(|p| !matches!(p.reload, Reload::Manual))
            || self.shortcut.is_some()
            || self.action.is_some()
            || self.text.is_some()
        {
            if action == Action::Back {
                return self.input(B);
            }
            return Ok(true);
        }
        if self.connection_test.is_some() {
            let catalog = self.catalog();
            let effect = self
                .connection_test
                .as_mut()
                .and_then(|screen| screen.touch(action, catalog.as_deref()));
            return self.handle_connection_test_effect(effect);
        }
        self.message.clear();
        let model = model(&self.library, self.apps.as_deref(), self.wol.as_ref());
        let previous = self.browser.page();
        let effect = self.browser.touch(action, model);
        self.handle(previous, effect)
    }

    /// False exits the event loop. Consume platform actions before the next input.
    pub fn input(&mut self, keys: u64) -> Result<bool> {
        self.route_input(keys, None)
    }

    pub fn graphical_input(&mut self, keys: u64, page: &mut artemis_display::Page) -> Result<bool> {
        self.route_input(keys, Some(page))
    }

    fn route_input(&mut self, keys: u64, page: Option<&mut artemis_display::Page>) -> Result<bool> {
        if keys != u64::MAX && self.wake_host.is_some() {
            return Ok(self.wake_input(artemis_display::Action::Buttons(keys), page));
        }
        // The platform shutdown sentinel must never wait for user input.
        if keys == u64::MAX {
            return Ok(false);
        }
        if self.exit_prompt {
            if keys == B {
                self.exit_prompt = false;
            }
            return Ok(keys != artemis_host_ui::keys::A);
        }
        if keys & PLUS != 0 {
            if keys == PLUS
                && self.pending.is_none()
                && self.stream_error.is_none()
                && self.connection_test.is_none()
                && self.text.is_none()
                && self.action.is_none()
                && self.page().confirmation.is_none()
            {
                self.exit_prompt = true;
            }
            return Ok(true);
        }
        if self.stream_error.is_some() {
            if keys & (artemis_host_ui::keys::A | B) != 0 {
                self.stream_error = None;
                if keys != artemis_host_ui::keys::A {
                    self.relaunch = None;
                }
                if matches!(self.retry, Some(Retry::Launch(_))) {
                    if let Some(Retry::Launch(last)) = self.retry.take() {
                        if keys == artemis_host_ui::keys::A && self.apps.is_some() {
                            self.relaunch = Some(last);
                        }
                    }
                }
                if let Some(input) = self.retry.take() {
                    #[cfg(all(feature = "switch-usb-probe", target_os = "horizon"))]
                    if keys != artemis_host_ui::keys::A
                        && matches!(&input, Retry::Add(AddInput::Selected(c)) if c.is_direct() && artemis_discovery::usb_hint(&c.target_address))
                    {
                        // Leave Retry on the live link. Back abandons this
                        // failed cable attempt and releases its local sockets.
                        unsafe extern "C" {
                            fn artemis_usb_stop();
                        }
                        // SAFETY: the console runs on the worker's owner thread.
                        unsafe { artemis_usb_stop() };
                    }
                    if keys == artemis_host_ui::keys::A {
                        match input {
                            Retry::Launch(_) => {}
                            Retry::Add(selection) => self.add(selection)?,
                            Retry::Connect(index, identity) => {
                                if !self
                                    .library
                                    .hosts
                                    .list()
                                    .get(index)
                                    .is_some_and(|h| h.credential_id() == identity)
                                {
                                    return Err("Saved host changed. Select it again.".into());
                                }
                                self.connect(index, false)?;
                            }
                        }
                    }
                    return Ok(true);
                }
                // A retired job can still be joining. Its poll will start
                // the one required refresh once this dialog is gone.
                if self.pending.is_none() {
                    self.refresh()?;
                }
            }
            return Ok(true);
        }
        if self.stale() {
            return Ok(true);
        }
        if let Some(pending) = self
            .pending
            .as_mut()
            .filter(|p| !matches!(p.reload, Reload::Manual))
        {
            if keys & B != 0 {
                if matches!(pending.reload, Reload::Queued(_)) {
                    // Only the read-only refresh has started. Drop the queued
                    // command and keep refreshing the authenticated grid.
                    pending.reload = Reload::Manual;
                    self.message = "Loading applications...".into();
                } else if pending.cancel.cancel() {
                    self.message = "Cancelling...".into();
                    if pending.pairing.is_some() {
                        let stage = pending.cancel.progress.summary();
                        self.pair_event(format!("Cancel signalled {stage}"));
                        return Ok(true);
                    }
                    if let Some(start) = pending.host_check {
                        let stage = pending.cancel.progress.host_stage();
                        self.pair_event(format!(
                            "PC check cancel requested last_stage={stage} elapsed_ms={}",
                            start.elapsed().as_millis()
                        ));
                    }
                }
            }
            return Ok(true);
        }
        if self.shortcut.is_some() {
            if keys & B != 0 {
                self.shortcut = None;
                self.message.clear();
            }
            return Ok(true);
        }
        if self.action.is_some() || self.text.is_some() || keys == 0 {
            return Ok(true);
        }
        if let Some(screen) = &mut self.connection_test {
            let effect = screen.input(keys);
            return self.handle_connection_test_effect(effect);
        }
        self.message.clear();
        let model = model(&self.library, self.apps.as_deref(), self.wol.as_ref());
        let previous = self.browser.page();
        let effect = match page {
            Some(screen) => self.browser.controller(keys, model, screen),
            None => self.browser.input(keys, model),
        };
        self.handle(previous, effect)
    }

    fn handle(&mut self, previous: artemis_host_ui::Page, effect: Option<Effect>) -> Result<bool> {
        if previous == artemis_host_ui::Page::Discovery && previous != self.browser.page() {
            if let Some(scan) = &self.auto_scan {
                scan.cancel.cancel();
            }
        }
        if let Some(effect) = effect {
            if let Some(pending) = self
                .pending
                .as_mut()
                .filter(|p| matches!(p.reload, Reload::Manual))
            {
                match effect {
                    Effect::Refresh(_) => return Ok(true),
                    Effect::Launch(_) | Effect::Quit { .. } => {
                        pending.reload = Reload::Queued(Box::new(effect));
                        self.message = "Loading applications...    B  Cancel".into();
                        return Ok(true);
                    }
                    Effect::Disconnect => {
                        pending.cancel.cancel();
                        pending.reload = Reload::Other;
                    }
                    _ => {}
                }
            }
            return self.dispatch(effect);
        }
        if !self.browser.reviewing_forgotten() {
            self.forgotten = None;
        }
        if previous != self.browser.page()
            && self.browser.page() == artemis_host_ui::Page::HostOptions
        {
            self.check_host(self.browser.host_index(), true)?;
        }
        Ok(true)
    }

    fn dispatch(&mut self, effect: Effect) -> Result<bool> {
        match effect {
            Effect::About => self.action = Some(Action::About),
            Effect::Benchmarks => {
                #[cfg(any(test, target_os = "horizon"))]
                {
                    self.action = Some(Action::Benchmarks);
                }
            }
            Effect::AriaLink => {
                #[cfg(all(feature = "switch-usb-probe", any(test, target_os = "horizon")))]
                {
                    self.action = Some(Action::AriaLink);
                }
            }
            Effect::Exit => return Ok(false),
            Effect::InspectHost(index) => self.check_host(index, true)?,
            Effect::Settings | Effect::SettingsTab(_) => {
                self.clear_connection_test();
                self.settings_tab = if let Effect::SettingsTab(index) = effect {
                    Some(index)
                } else {
                    None
                };
                self.profile_action = None;
                self.action = Some(Action::Preferences { host: None });
            }
            Effect::AddHost => {
                let title = if self.browser.page() == artemis_host_ui::Page::Discovery {
                    "Host addresses, separated by commas"
                } else {
                    "Host address or IP"
                };
                self.keyboard(Text::Address, title, String::new());
            }
            Effect::AddSubnet(subnet) => {
                let prefix = subnet.input_prefix.clone();
                self.keyboard(Text::Subnet(subnet), "Host IP on this VPN subnet", prefix);
            }
            Effect::Discover => self.discover()?,
            Effect::SaveCandidate(candidate) => {
                self.library.mesh.routes().validate_candidate(&candidate)?;
                self.add(AddInput::Selected(candidate))?;
            }
            Effect::Connect(i) => {
                self.clear_connection_test();
                self.connect(i, false)?;
            }
            Effect::Pair(i) => self.connect(i, true)?,
            Effect::RetryForgotten(address) => {
                let review = self.forgotten.take().ok_or("Please add the host again.")?;
                if review.address() != address {
                    return Err("Host address changed".into());
                }
                review.check(&self.library)?;
                self.authenticate(address, Some(PairSource::Forgotten), move |pin, cancel| {
                    Ok(Reply::Recovered(Box::new(
                        review.pair(pin.as_deref().ok_or("Missing PIN")?, cancel)?,
                    )))
                })?;
            }
            Effect::ImportSettings(source) => {
                self.library.import_settings(source)?;
                self.browser.saved(0);
                self.message = "Settings imported. Pair hosts with a PIN.".into();
            }
            Effect::ImportIdentity { host, source } => {
                self.library.import_identity(host, source)?;
                self.message = "Identity imported. Choose Connect to pair with a PIN.".into();
            }
            Effect::VerifyRoute {
                host,
                endpoint,
                address,
                provider,
                pair,
            } => {
                let review = self.route_review.take().ok_or("Review the route again")?;
                if (host, endpoint, address.as_str(), provider.as_str(), pair)
                    != (
                        review.host,
                        review.endpoint,
                        review.address(),
                        review.provider(),
                        review.pair(),
                    )
                {
                    return Err("VPN route changed".into());
                }
                review.check_selection(&self.library)?;
                self.verify_connect_route(*review)?;
            }
            #[cfg(target_os = "horizon")]
            Effect::CombinationTest(i) => {
                self.clear_connection_test();
                self.action = Some(Action::CombinationTest(i));
            }
            #[cfg(not(target_os = "horizon"))]
            Effect::CombinationTest(_) => {
                return Err("Combination Test requires Switch playback".into())
            }
            Effect::ConnectionTest(i) => self.start_connection_test(i)?,
            Effect::CheckHost(i) => self.check_host(i, false)?,
            Effect::Wake(i) => self.wake(i)?,
            Effect::WakeMac(i) => {
                let host = self.library.hosts.list().get(i).ok_or("Unknown host")?;
                let key = host.profile_key("").to_owned();
                if key.is_empty() {
                    return Err("Save a host address first".into());
                }
                let initial = self
                    .wol
                    .as_ref()
                    .ok_or("Cannot read Wake-on-LAN settings")?
                    .get(&key)
                    .mac;
                self.keyboard(
                    Text::WakeMac(key),
                    "Wake-on-LAN MAC (blank for Auto)",
                    initial,
                );
            }
            Effect::Endpoint(h, i, a) => {
                use artemis_host_ui::EndpointAction::*;
                let target = self.library.target(h)?;
                let host = &self.library.hosts.list()[h];
                let mut endpoints = host.endpoints.iter().collect::<Vec<_>>();
                endpoints.sort_by_key(|e| e.priority);
                let e = endpoints.get(i).ok_or("Unknown address")?;
                match a {
                    Add => {
                        self.keyboard(Text::Endpoint(h, i, a), "Add IP or hostname", String::new())
                    }
                    Edit => {
                        self.keyboard(Text::Endpoint(h, i, a), "Edit address", e.address.clone())
                    }
                    Label => {
                        self.keyboard(Text::Endpoint(h, i, a), "Label (optional)", e.label.clone())
                    }
                    Test => {
                        let check = target.single_endpoint(i)?;
                        self.browser.clear_status();
                        self.start("Testing address...    B  Cancel", move |cancel| {
                            Ok(Reply::Checked(h, check.check_selected_host(&cancel)?))
                        })?;
                        self.watched = Some((h, target));
                    }
                    _ => {
                        self.library.change_endpoint(h, i, a, "")?;
                        self.browser.clear_status();
                    }
                }
            }
            Effect::MoveHost { from, to } => {
                self.library.move_host(from, to)?;
                self.browser.host_moved(to);
            }
            Effect::RenameHost(i) => {
                let name = self
                    .library
                    .hosts
                    .list()
                    .get(i)
                    .ok_or("Unknown host")?
                    .hostname
                    .clone();
                self.keyboard(Text::Host(i), "Rename host", name);
            }
            Effect::DeleteHost(i) => {
                self.clear_connection_test();
                self.library.forget(i)?;
                self.browser
                    .saved(i.min(self.library.hosts.list().len().saturating_sub(1)));
            }
            Effect::Disconnect => {
                self.relaunch = None;
                self.watched = None;
                self.clear_connection_test();
                self.art.clear();
                self.apps = None;
            }
            Effect::Refresh(i) => self.request_apps(i, Reload::Manual)?,
            Effect::Search => self.keyboard(
                Text::Search,
                "Search applications",
                self.browser.query().into(),
            ),
            Effect::ShowWebConfig(url) => {
                if self
                    .apps
                    .as_ref()
                    .is_some_and(|apps| apps.host.route() != artemis_host::Route::Direct)
                {
                    return Err("Scan the QR code from a device on the same VPN.".into());
                }
                self.action = Some(Action::Web(url));
            }
            Effect::Favorite { host, app, on } => {
                self.library.favorite(host, &app, on)?;
                if !on {
                    self.browser.favorite_removed(model(
                        &self.library,
                        self.apps.as_deref(),
                        self.wol.as_ref(),
                    ));
                }
            }
            Effect::OpenFavorite { host, app } => {
                let link = crate::launch_links::Pending::favorite(&self.library.hosts, host, &app)
                    .ok_or("Host, app or profile changed. Please choose again.")?;
                self.open_link(link)?;
            }
            Effect::Profile { host, action } => {
                self.clear_connection_test();
                self.profile(host, action)?;
            }
            Effect::Launch(request) => {
                self.art.pause();
                self.connection_test = None;
                let apps = self.apps.as_ref().ok_or("Not connected")?;
                let key = self.profile_key(request.host)?.to_owned();
                let mut profile = self
                    .library
                    .settings
                    .effective_profile(&self.library.profiles, &key);
                let host_identity = self
                    .library
                    .hosts
                    .list()
                    .get(request.host)
                    .map(|h| h.credential_id())
                    .unwrap_or_default();
                if !request.input_only {
                    if let Some(bitrate_override) = self.next_stream_bitrate.take() {
                        if let Ok(configured_kbps) = u32::try_from(profile.bitrate_kbps) {
                            if bitrate_override.matches(&LaunchBinding {
                                credential_id: &host_identity,
                                address: &apps.host.address().to_string(),
                                stream_address: apps.host.stream_address(),
                                route: apps.host.route(),
                                profile_key: &key,
                                profile_id: &profile.id,
                                configured_kbps,
                            }) {
                                profile.bitrate_kbps = bitrate_override.suggested_kbps as i32;
                            }
                        }
                    }
                }
                self.relaunch = None;
                self.launched = Some(Relaunch {
                    host: request.host,
                    identity: host_identity,
                    app: request.app.clone(),
                    input_only: request.input_only,
                });
                self.action = Some(Action::Launch {
                    host: apps.host.clone(),
                    app: request.app,
                    profile,
                    encrypted: self.library.settings.global.stream_encryption,
                    input_only: request.input_only,
                });
            }
            Effect::Quit { host, app_id } => self.quit(host, app_id)?,
        }
        Ok(true)
    }

    /// Launch only what is still there, and never over another running app.
    fn launch_again(&mut self, index: usize, last: Relaunch) -> Result<()> {
        let same_host = index == last.host
            && self
                .library
                .hosts
                .list()
                .get(index)
                .is_some_and(|h| h.credential_id() == last.identity);
        let apps = self.apps.as_ref().ok_or("Not connected")?;
        let running = apps.host.info().current_game;
        let app = apps
            .apps
            .iter()
            .find(|a| a.id == last.app.id && a.uuid == last.app.uuid)
            .cloned();
        match app {
            Some(app) if same_host && (running == 0 || running == app.id) => {
                self.dispatch(Effect::Launch(artemis_host_ui::LaunchAction {
                    host: index,
                    resume: running == app.id,
                    app,
                    input_only: last.input_only,
                }))?;
            }
            _ => self.message = "App changed or host busy. Choose it again.".into(),
        }
        Ok(())
    }

    pub fn render(&self) -> String {
        self.render_text(true)
    }

    /// Set ansi for the libnx console. Plain desktop output preserves Unicode.
    pub fn render_text(&self, ansi: bool) -> String {
        if self.wake_host.is_some() {
            return format!("{}\n", self.message);
        }
        if let Some((host, pin)) = self.pairing() {
            let clear = if ansi { "\x1b[2J\x1b[H" } else { "" };
            let prompt = if pin.is_empty() {
                "Verifying host certificate...".to_owned()
            } else {
                format!("Enter {pin} on the host.")
            };
            return format!("{clear}Pair up\n\n{host}\n\n{prompt}\n\nB  Cancel\n");
        }
        if let Some(dialog) = self.stream_dialog(ansi) {
            let clear = if ansi { "\x1b[2J\x1b[H" } else { "" };
            return format!(
                "{clear}{}\n\n{}    {}\n",
                dialog.message, dialog.accept, dialog.cancel
            );
        }
        if self.exit_prompt {
            let clear = if ansi { "\x1b[2J\x1b[H" } else { "" };
            let message = if self.apps.is_some() {
                "Exit AriaNX?\nKeep the PC session running."
            } else {
                "Exit AriaNX?"
            };
            return format!("{clear}{message}\n\nA Exit AriaNX    B Cancel\n");
        }
        if let Some(screen) = &self.connection_test {
            return screen.render_text(self.catalog().as_deref(), ansi);
        }
        let snapshot = model(&self.library, self.apps.as_deref(), self.wol.as_ref());
        let catalog = self.catalog();
        let mut result = match catalog.as_deref() {
            Some(c) => crate::localized::host_console(c, &self.browser, snapshot, ansi),
            None if ansi => self.browser.render_console(snapshot),
            None => self.browser.render(snapshot),
        };
        if let Some(details) = catalog
            .as_deref()
            .and_then(|c| integration::details(&self.browser, snapshot, c, ansi))
        {
            result.push_str(&details.text(ansi));
        }
        if !self.message.is_empty() {
            result.push('\n');
            if let Some(c) = catalog {
                result.push_str(&crate::localized::console_status(&c, &self.message, ansi));
            } else {
                result.push_str(&self.message);
            }
        }
        result
    }
}

impl Console {
    /// Stop the network worker before libnx closes sockets. Never publish
    /// results at exit, even if the worker won the cancellation race.
    pub fn stop_worker(&mut self) {
        // Request every cancellation before waiting on any one owner.
        if let Some(scan) = &self.auto_scan {
            scan.cancel.cancel();
        }
        if let Some(pending) = &self.pending {
            pending.cancel.cancel();
        }
        if let Some((_, task)) = self.retiring_check.take() {
            let _ = task.join();
        }
        if let Some(scan) = self.auto_scan.take() {
            let _ = scan.task.join();
        }
        if let Some(pending) = self.pending.take() {
            let _ = pending.task.join();
            if pending.pairing.is_some() {
                self.pair_event(format!("{} result=exit", pending.cancel.progress.summary()));
            }
        }
    }
}

impl Drop for Console {
    fn drop(&mut self) {
        self.stop_worker();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use artemis_host_ui::keys::*;
    use std::{fs, path::PathBuf, thread, time::Instant};

    struct Home(PathBuf);

    impl Home {
        fn new(name: &str) -> Self {
            let path =
                std::env::temp_dir().join(format!("artemis-ui-{name}-{}", std::process::id()));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
        fn open(&self) -> Console {
            Console::with_locale(Library::open(&self.0).unwrap(), "en-US".into())
        }
    }
    impl Drop for Home {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    fn wait(ui: &mut Console) {
        let end = Instant::now() + Duration::from_secs(10);
        while ui.pending.is_some() {
            ui.poll();
            assert!(Instant::now() < end, "{}", ui.render());
            thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn a_post_wake_sidebar_destination_survives_the_return_to_the_browser() {
        let home = Home::new("wake-destination");
        let mut ui = home.open();
        ui.network([192, 168, 1, 7], [255, 255, 255, 0]);
        ui.start("Old request", |_| Err("old".into())).unwrap();
        let old = ui.pending.as_ref().unwrap().cancel.clone();
        crate::app_lifecycle::artemis_lifecycle_notify(crate::app_lifecycle::BACKGROUND);
        assert!(old.stale_link() && old.commit_quit().is_err());
        ui.prepare_destination();
        wait(&mut ui);
        assert!(ui.wake_link);
        ui.network([192, 168, 1, 7], [255, 255, 255, 0]);
        assert!(!ui.wake_link);
        ui.start("New destination", |_| {
            Ok(Reply::Found(Host {
                address: "after-wake.local".into(),
                ..Default::default()
            }))
        })
        .unwrap();
        assert!(!crate::app_lifecycle::take_wake());
        assert!(!ui.pending.as_ref().unwrap().cancel.cancelled());
        wait(&mut ui);
        assert_eq!(ui.library.hosts.list()[0].address, "after-wake.local");
    }

    #[test]
    fn wake_retires_a_completed_host_job_even_if_back_could_not_cancel_it() {
        let home = Home::new("wake-late");
        let mut ui = home.open();
        ui.start("Checking host", |_| {
            Ok(Reply::Found(Host {
                address: "late.local".into(),
                ..Default::default()
            }))
        })
        .unwrap();
        let pending = ui.pending.as_mut().unwrap();
        pending.pairing = Some(("late.local".into(), "1234".into()));
        let token = pending.cancel.clone();
        ui.exit_prompt = true;
        ui.on_wake();
        ui.on_wake();
        assert!(token.stale_link());
        assert!(!ui.exit_prompt && ui.pairing().is_none());
        wait(&mut ui);
        assert!(ui.library.hosts.list().is_empty());
        assert!(ui.wake_host.is_none() && ui.take_action().is_none());
    }

    #[test]
    fn wake_retries_back_off_and_require_manual_retry_after_the_limit() {
        let home = Home::new("wake-backoff");
        let mut ui = home.open();
        ui.apply(Reply::Found(Host {
            address: "192.168.1.10".into(),
            ..Default::default()
        }))
        .unwrap();
        let id = ui.library.hosts.list()[0].credential_id();
        ui.wake_host = Some(Box::new(wake::Wake::new(0, id)));
        ui.network([192, 168, 1, 4], [255, 255, 255, 0]);
        let mut now = Instant::now();
        for delay in [2, 5, 10, 20, 0] {
            assert!(ui.reconnect_after_wake(now));
            // This fixture deliberately has no pin. It cannot pair or launch.
            wait(&mut ui);
            assert!(ui.pending.is_none() && ui.take_action().is_none());
            assert!(ui.wake_host.is_some());
            ui.wake_failed(now);
            if delay != 0 {
                now += Duration::from_secs(delay);
                assert!(!ui.reconnect_after_wake(now - Duration::from_millis(1)));
            }
        }
        assert!(ui.message.contains("Y  Retry"));
        assert!(!ui.reconnect_after_wake(now + Duration::from_secs(300)));
        ui.input(Y).unwrap();
        assert!(ui.reconnect_after_wake(now));
        ui.input(B).unwrap();
        assert!(ui.wake_host.is_none());
        ui.stop_worker();
        assert!(ui.apps.is_none() && ui.take_action().is_none());
    }

    #[cfg(feature = "switch-usb-probe")]
    #[test]
    fn wake_on_usb_waits_for_the_cable_even_with_wifi() {
        let home = Home::new("wake-usb");
        let mut ui = home.open();
        ui.apply(Reply::Found(Host {
            address: "usb-missing.invalid".into(),
            ..Default::default()
        }))
        .unwrap();
        let mut wake = wake::Wake::new(0, ui.library.hosts.list()[0].credential_id());
        wake.usb = true;
        ui.wake_host = Some(Box::new(wake));
        for _ in 0..8 {
            ui.network([192, 168, 1, 7], [255, 255, 255, 0]);
            ui.poll();
            assert!(ui.message.contains("Waiting for Aria Link"));
            assert!(ui.pending.is_none());
        }
        ui.input(B).unwrap();
        assert!(!ui.reconnecting());
    }

    #[test]
    fn wake_waits_for_network_but_never_retargets_or_overrides_navigation() {
        let home = Home::new("wake-route");
        let mut ui = home.open();
        ui.apply(Reply::Found(Host {
            address: "192.168.1.10".into(),
            ..Default::default()
        }))
        .unwrap();
        ui.network([0; 4], [0; 4]);
        let id = ui.library.hosts.list()[0].credential_id();
        ui.wake_host = Some(Box::new(wake::Wake::new(0, id.clone())));
        assert!(!ui.poll());
        ui.network([0; 4], [0; 4]);
        assert!(ui.poll());
        assert!(ui.wake_host.is_some() && ui.pending.is_none());
        ui.input(B).unwrap();
        assert!(ui.wake_host.is_none());
        ui.wake_host = Some(Box::new(wake::Wake::new(0, id)));
        ui.library.forget(0).unwrap();
        ui.network([192, 168, 1, 20], [255, 255, 255, 0]);
        assert!(ui.poll());
        assert!(ui.wake_host.is_none() && ui.pending.is_none());
    }

    #[test]
    fn offline_host_actions_explain_how_to_reconnect_before_trying_routes() {
        let home = Home::new("offline-host");
        let mut ui = home.open();
        ui.apply(Reply::Found(Host {
            address: "192.168.1.10".into(),
            ..Default::default()
        }))
        .unwrap();
        ui.network([0; 4], [0; 4]);
        ui.check_host(0, true).unwrap();
        for error in [ui.connect(0, false), ui.check_host(0, false)] {
            let message = error.unwrap_err().to_string();
            assert!(message.contains("Wi-Fi or Ethernet"));
            assert!(!message.contains("VPN"));
        }
        assert!(ui.pending.is_none());
        ui.network([192, 168, 1, 20], [255, 255, 255, 0]);
        ui.require_host_network(0).unwrap();
    }

    #[test]
    fn shutdown_joins_pairing_and_records_no_code_or_address() {
        let home = Home::new("pair-exit");
        let mut ui = home.open();
        ui.authenticate(
            "private.example".into(),
            Some(PairSource::Connect),
            |_, cancel| {
                while !cancel.cancelled() {
                    thread::sleep(Duration::from_millis(1));
                }
                Err("cancelled".into())
            },
        )
        .unwrap();
        ui.stop_worker();
        ui.stop_worker();
        assert!(ui.pairing().is_none());
        assert_eq!(ui.pairing_events().collect::<Vec<_>>(), [
            "Pairing attempt 1 source=Connect",
            "Pairing attempt 1 stage=checking PC reply_lost=false cleanup_requested=false result=exit",
        ]);
    }

    fn wait_scan(ui: &mut Console) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while ui.auto_scan.is_some() {
            ui.poll();
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn add_host_autoscans_once_without_taking_focus_or_blocking_manual_entry() {
        let home = Home::new("passive-scan");
        let mut ui = home.open();
        ui.set_discovery(|_| Ok(vec![DiscoveryCandidate::direct("192.0.2.9:47989")]));
        let mut page = ui.graphical_page();
        assert!(page.rows[1].detail.contains("Discovering"));
        assert!(ui.auto_scan.is_some() && ui.pending.is_none());
        ui.graphical_input(DOWN, &mut page).unwrap();
        let selected = ui.graphical_page().selected;
        assert_eq!(selected, 1);
        wait_scan(&mut ui);
        let page = ui.graphical_page();
        assert_eq!(page.selected, selected);
        assert!(page.rows.iter().any(|row| row.detail.contains("192.0.2.9")));
        assert!(ui.auto_scan.is_none());

        let mut ui = home.open();
        ui.set_discovery(|_| Ok(vec![DiscoveryCandidate::direct("192.0.2.10")]));
        ui.graphical_page();
        ui.input(X).unwrap();
        wait_scan(&mut ui);
        assert!(matches!(ui.take_action(), Some(Action::Keyboard { .. })));
        ui.text(None).unwrap();
        assert!(ui.render().contains("192.0.2.10"));
    }

    #[test]
    fn failed_manual_add_preserves_an_already_completed_scan() {
        let home = Home::new("scan-manual-add");
        let mut ui = home.open();
        ui.set_discovery(|_| Ok(vec![DiscoveryCandidate::direct("192.0.2.9")]));
        ui.graphical_page();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !ui.auto_scan.as_ref().unwrap().task.is_finished() {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(1));
        }
        ui.start("Checking host...", |_| Err("Bad address".into()))
            .unwrap();
        wait(&mut ui);
        wait_scan(&mut ui);
        assert_eq!(ui.message, "Bad address");
        assert!(ui.render().contains("192.0.2.9"));
    }

    #[test]
    fn empty_scan_offers_retry_and_next_manual_result_clears_it() {
        let home = Home::new("scan-empty");
        let mut ui = home.open();
        ui.set_discovery(|_| Ok(vec![]));
        ui.graphical_page();
        wait_scan(&mut ui);
        assert!(ui.graphical_page().rows[1]
            .detail
            .contains("No hosts found"));
        ui.set_discovery(|_| Ok(vec![DiscoveryCandidate::direct("192.0.2.9")]));
        ui.input(Y).unwrap();
        wait(&mut ui);
        assert!(ui.graphical_page().rows[1].detail.is_empty());
        assert!(ui.render().contains("192.0.2.9"));
    }

    #[test]
    fn explicit_scan_takes_over_background_query_and_cancel_sticks() {
        let home = Home::new("scan-promote");
        let mut ui = home.open();
        ui.set_discovery(|token| {
            while !token.cancelled() {
                thread::sleep(Duration::from_millis(1));
            }
            Ok(vec![DiscoveryCandidate::direct("192.0.2.9")])
        });
        ui.graphical_page();
        let worker = ui.auto_scan.as_ref().unwrap().task.thread().id();
        ui.input(Y).unwrap();
        assert!(ui.auto_scan.is_none());
        assert_eq!(ui.pending.as_ref().unwrap().task.thread().id(), worker);
        ui.input(B).unwrap();
        wait(&mut ui);
        ui.graphical_page();
        assert!(!ui.render().contains("192.0.2.9"));
        assert!(ui.auto_scan.is_none() && ui.pending.is_none());
    }

    #[test]
    fn leaving_add_host_or_changing_network_retires_the_automatic_scan() {
        use artemis_display::Action::Tab;
        let home = Home::new("scan-retired");
        let mut ui = home.open();
        ui.library
            .remember(Host {
                address: "pc.local".into(),
                ..Default::default()
            })
            .unwrap();
        ui.set_discovery(|_| Ok(vec![DiscoveryCandidate::direct("192.0.2.9")]));
        ui.graphical_page();
        assert!(ui.auto_scan.is_none());
        ui.touch(Tab(1)).unwrap();
        ui.graphical_page();
        assert!(ui.auto_scan.is_some());
        ui.touch(Tab(0)).unwrap();
        wait_scan(&mut ui);
        assert_eq!(ui.graphical_page().tab, 0);
        ui.touch(Tab(1)).unwrap();
        ui.graphical_page();
        assert!(ui.auto_scan.is_some());
        ui.network([10, 0, 1, 1], [255, 255, 255, 0]);
        wait_scan(&mut ui);
        assert!(!ui.render().contains("192.0.2.9"));
    }

    #[test]
    fn link_change_retires_completed_scan_and_old_discovery_taps() {
        let home = Home::new("discovery-link");
        let mut ui = home.open();
        let first = [10, 0, 0, 1];
        let next = [10, 0, 1, 2];
        let mask = [255, 255, 255, 0];
        ui.network(first, mask);
        ui.set_discovery(|_| Ok(vec![DiscoveryCandidate::direct("192.0.2.9:47989")]));
        ui.discover().unwrap();
        let end = Instant::now() + Duration::from_secs(10);
        while !ui.pending.as_ref().unwrap().task.is_finished() {
            assert!(Instant::now() < end);
            thread::sleep(Duration::from_millis(2));
        }
        ui.network(next, mask);
        ui.network(first, mask);
        wait(&mut ui);
        assert!(!ui.render().contains("192.0.2.9"));
        assert!(ui.message.contains("Connection closed"));
        ui.discover().unwrap();
        ui.network(first, mask);
        wait(&mut ui);
        assert!(ui.render().contains("192.0.2.9"));
        ui.network(next, mask);
        ui.touch(artemis_display::Action::Activate(0)).unwrap();
        assert!(!ui.render().contains("192.0.2.9"));
        assert!(ui.pending.is_none() && ui.take_action().is_none());
    }

    #[test]
    fn same_ip_link_checks_ignore_missing_profile_but_reject_profile_or_gateway_changes() {
        let home = Home::new("network-profile");
        let mut ui = home.open();
        let ip = [10, 0, 0, 4];
        let mask = [255, 255, 255, 0];
        let router = [10, 0, 0, 1];
        ui.network_on(ip, mask, router, [0; 16]);
        let token = ui.link.token();
        for id in [1, 0, 1, 0] {
            ui.network_on(ip, mask, router, [id; 16]);
            assert!(!token.stale_link());
        }
        ui.apply(Reply::Discovered(
            vec![DiscoveryCandidate::direct("10.0.0.2:47989")],
            vec![],
        ))
        .unwrap();
        ui.network_on(ip, mask, router, [2; 16]);
        assert!(token.stale_link());
        ui.input(A).unwrap();
        assert!(ui.pending.is_none() && ui.take_action().is_none());
        assert!(!ui.render().contains("10.0.0.2"));
        let token = ui.link.token();
        ui.network_on(ip, mask, [10, 0, 0, 2], [0; 16]);
        assert!(token.stale_link());
        let token = ui.link.token();
        ui.network_on(ip, mask, [10, 0, 0, 2], [3; 16]);
        assert!(!token.stale_link());
    }

    #[test]
    fn link_change_drains_only_network_keyboard_and_discards_pair_confirmation() {
        let home = Home::new("keyboard-link");
        let mut ui = home.open();
        let mask = [255, 255, 255, 0];
        let ip = [10, 0, 0, 4];
        ui.input(X).unwrap();
        ui.take_action().unwrap();
        ui.network(ip, mask);
        ui.text(Some("10.0.0.99")).unwrap();
        assert!(ui.pending.is_none() && ui.text.is_none());
        assert!(ui.poll());
        let subnet = Subnet {
            cidr: "10.0.0.0/8".into(),
            input_prefix: "10.".into(),
            peer_id: "router".into(),
            via: "Router".into(),
        };
        ui.apply(Reply::Discovered(vec![], vec![subnet])).unwrap();
        ui.input(A).unwrap();
        ui.take_action().unwrap();
        ui.network([0; 4], [0; 4]);
        ui.text(None).unwrap();
        assert!(ui.poll());
        assert!(ui.pending.is_none() && ui.text.is_none());
        ui.apply(Reply::Found(Host {
            address: "127.0.0.1".into(),
            ..Default::default()
        }))
        .unwrap();
        ui.input(R).unwrap();
        // Only a previously paired PC offers "Pair again".
        ui.browser.set_unpaired(false);
        for key in [DOWN, DOWN, DOWN, A] {
            ui.input(key).unwrap();
        }
        assert!(ui.page().confirmation.is_some());
        ui.network(ip, mask);
        ui.touch(artemis_display::Action::Confirm).unwrap();
        assert!(ui.page().confirmation.is_none() && ui.pending.is_none());
        ui.keyboard(Text::Host(0), "Rename host", String::new());
        ui.take_action().unwrap();
        ui.network([0; 4], [0; 4]);
        ui.text(Some("Local rename")).unwrap();
        assert_eq!(ui.library.hosts.list()[0].hostname, "Local rename");
    }

    #[test]
    fn native_discovery_runs_without_ipv4_and_preserves_cancel() {
        let home = Home::new("native-search");
        let mut ui = home.open();
        ui.set_discovery(|_| Ok(vec![DiscoveryCandidate::direct("192.0.2.9:47989")]));
        ui.discover().unwrap();
        wait(&mut ui);
        assert!(ui.render().contains("192.0.2.9"));
        ui.set_discovery(|token| {
            token.cancel();
            Ok(vec![DiscoveryCandidate::direct("192.0.2.10:47989")])
        });
        ui.discover().unwrap();
        wait(&mut ui);
        assert!(!ui.render().contains("192.0.2.10"));
        ui.set_discovery(|_| Err("Bonjour unavailable".into()));
        ui.discover().unwrap();
        wait(&mut ui);
        assert!(ui.render().contains("Bonjour unavailable"));
    }

    #[test]
    fn saved_language_changes_without_reopening_or_translating_host_data() {
        let home = Home::new("language");
        let mut ui = Console::with_locale(Library::open(&home.0).unwrap(), "fr_CA.UTF-8".into());
        ui.library_mut().settings.global.app_locale = "auto".into();
        assert!(ui.render_text(false).contains("Aucun hôte"));
        assert!(ui.render().contains("Aucun hote"));
        assert!(ui.render().is_ascii());
        assert!(ui
            .page()
            .rows
            .iter()
            .any(|r| r.label.contains("Aucun hôte")));
        ui.library_mut()
            .remember(artemis_library::Host {
                hostname: "Back".into(),
                address: "pc.local".into(),
                ..Default::default()
            })
            .unwrap();
        assert!(ui.page().rows.iter().any(|r| r.label == "Back"));
        ui.keyboard(Text::Host(0), "Rename host", "Back".into());
        let Some(Action::Keyboard { title, initial }) = ui.take_action() else {
            panic!()
        };
        assert_ne!(title, "Rename host");
        assert_eq!(initial, "Back");
        ui.text(None).unwrap();

        ui.message = "Loading applications...    B  Cancel".into();
        assert!(ui
            .render_text(false)
            .contains("Chargement des applications"));
        ui.library_mut().settings.global.app_locale = "en-US".into();
        assert!(ui.render_text(false).contains("Loading applications..."));
        assert!(ui.render_text(false).contains("Back"));
        ui.input(X).unwrap();
        assert!(
            matches!(ui.take_action(), Some(Action::Keyboard {title, ..}) if title == "Host address or IP")
        );
        ui.library_mut().settings.global.app_locale = "auto".into();
        assert_eq!(ui.catalog().unwrap().code(), "fr");
    }

    #[test]
    fn discovery_opens_the_selected_subnet_keyboard_and_keeps_routes_on_cancel() {
        let home = Home::new("subnet");
        let mut ui = home.open();
        let subnet = Subnet {
            cidr: "10.44.0.0/16".into(),
            input_prefix: "10.44.".into(),
            peer_id: "peer".into(),
            via: "東京".into(),
        };
        ui.apply(Reply::Discovered(vec![], vec![subnet])).unwrap();
        let page = ui.page();
        assert!(page.rows[0].label.contains("10.44.0.0/16"));
        assert_eq!(page.rows[0].detail, "東京");
        ui.touch(artemis_display::Action::Activate(0)).unwrap();
        assert!(
            matches!(ui.take_action(),Some(Action::Keyboard {initial,..}) if initial=="10.44.")
        );
        assert!(ui.text(Some("10.45.0.2")).is_err());
        assert!(ui.pending.is_none());
        ui.input(A).unwrap();
        ui.take_action();
        ui.text(None).unwrap();
        ui.input(X).unwrap();
        assert!(
            matches!(ui.take_action(),Some(Action::Keyboard {title, initial}) if initial.is_empty() && title.contains("commas"))
        );
        assert!(ui.text(Some("10.1.1.1,https://bad")).is_err());
        assert!(ui.pending.is_none() && ui.library.hosts.list().is_empty());
    }

    #[test]
    fn add_does_not_trust_http_pair_status_or_save_before_pin_completion() {
        use std::{io::Write, net::TcpListener};
        let home = Home::new("pin-add");
        let mut ui = home.open();
        let http = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = http.local_addr().unwrap().to_string();
        ui.input(X).unwrap();
        ui.take_action();
        ui.text(Some(&address)).unwrap();
        http.set_nonblocking(true).unwrap();
        let mut stream = None;
        let until = Instant::now() + Duration::from_secs(5);
        while stream.is_none() {
            stream = http.accept().ok().map(|(s, _)| s);
            assert!(Instant::now() < until);
            thread::sleep(Duration::from_millis(2));
        }
        let mut socket = stream.unwrap();
        socket.set_nonblocking(false).unwrap();
        let info = include_str!("../../host/tests/server.xml");
        write!(
            socket,
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{info}",
            info.len()
        )
        .unwrap();
        while !ui.poll() {
            assert!(Instant::now() < until);
            thread::sleep(Duration::from_millis(2));
        }
        assert!(ui.library.hosts.list().is_empty());
        drop(socket);
        drop(http);
        wait(&mut ui);
        let dialog = ui.graphical_page().confirmation.unwrap();
        assert!(dialog.accept.contains("Retry") && dialog.cancel.contains("Back"));
        assert!(ui
            .pairing_events()
            .any(|e| e.contains("stage=requesting certificate") && e.contains("result=failed")));
        ui.touch(artemis_display::Action::Confirm).unwrap();
        assert!(ui.pending.is_some());
        wait(&mut ui);
        assert!(ui.graphical_page().confirmation.is_some());
        ui.input(B).unwrap();
        assert!(ui.graphical_page().confirmation.is_none());
        assert!(ui.library.hosts.list().is_empty() && home.open().library.hosts.list().is_empty());
    }

    #[test]
    fn wake_mac_editor_keeps_host_identity_and_clears_to_auto() {
        let home = Home::new("wol-mac");
        let mut ui = home.open();
        let mut host = Host::default();
        host.add_endpoint("LAN", "192.0.2.4");
        host.mac = "00:11:22:33:44:55".into();
        let key = host.profile_key("").to_owned();
        ui.library.remember(host).unwrap();
        let page = ui.browser.page();
        ui.handle(page, Some(Effect::WakeMac(0))).unwrap();
        ui.take_action();
        for value in ["12:34:56:78:9a:bc", "12-34-56-78-9A-bC", "123456789abc"] {
            ui.text(Some(value)).unwrap();
            assert_eq!(
                home.open().wol.as_ref().unwrap().get(&key).mac,
                "123456789ABC"
            );
            ui.handle(page, Some(Effect::WakeMac(0))).unwrap();
            ui.take_action();
        }
        assert!(ui.text(Some("000000000000")).is_err());
        assert_eq!(
            home.open().wol.as_ref().unwrap().get(&key).mac,
            "123456789ABC"
        );
        assert_eq!(ui.library.hosts.list()[0].mac, "00:11:22:33:44:55");
        ui.handle(page, Some(Effect::WakeMac(0))).unwrap();
        ui.take_action();
        assert!(ui.text(Some("bad")).is_err());
        assert_eq!(ui.wol.as_ref().unwrap().get(&key).mac, "123456789ABC");
        ui.handle(page, Some(Effect::WakeMac(0))).unwrap();
        ui.take_action();
        ui.text(Some("")).unwrap();
        assert_eq!(home.open().wol.as_ref().unwrap().get(&key).mac, "");
    }

    #[test]
    fn root_touch_back_focuses_then_exits_but_cancels_prompts_and_workers_first() {
        use artemis_display::Action as Tap;
        let home = Home::new("sidebar-touch");
        let mut ui = home.open();
        ui.graphical_page();
        ui.touch(Tap::Activate(2)).unwrap();
        ui.graphical_page();
        ui.touch(Tap::Activate(0)).unwrap();
        assert!(ui.graphical_page().confirmation.is_some());
        assert!(ui.touch(Tap::Back).unwrap());
        assert!(ui.graphical_page().confirmation.is_none());
        assert_eq!(ui.browser.tab_focus(), None);
        assert!(ui.touch(Tap::Back).unwrap());
        assert_eq!(ui.graphical_page().tab, 0);
        assert!(ui.touch(Tap::Back).unwrap());
        assert_eq!(ui.graphical_page().tab_focus, Some(0));
        ui.start("busy", |token| {
            while !token.cancelled() {
                thread::sleep(Duration::from_millis(1));
            }
            Err("cancelled".into())
        })
        .unwrap();
        assert!(ui.touch(Tap::Back).unwrap());
        wait(&mut ui);
        assert_eq!(ui.graphical_page().tab_focus, Some(0));
        assert!(!ui.touch(Tap::Back).unwrap());
    }

    #[test]
    fn first_graphical_host_gets_exactly_one_passive_status_request_and_no_pin() {
        use std::{io::Write, net::TcpListener};
        let home = Home::new("sidebar-first");
        let http = TcpListener::bind("127.0.0.1:0").unwrap();
        http.set_nonblocking(true).unwrap();
        home.open()
            .library
            .remember(Host {
                address: http.local_addr().unwrap().to_string(),
                ..Default::default()
            })
            .unwrap();
        let mut ui = home.open();
        ui.network([127, 0, 0, 1], [255, 0, 0, 0]);
        assert_eq!(ui.graphical_page().tab, 0);
        assert_eq!(ui.watched.as_ref().map(|(i, _)| *i), Some(0));
        assert!(ui.graphical_page().pairing.is_none());
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut socket = loop {
            if let Ok((s, _)) = http.accept() {
                break s;
            }
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(2));
        };
        socket.set_nonblocking(false).unwrap();
        let info = include_str!("../../host/tests/server.xml");
        write!(
            socket,
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{info}",
            info.len()
        )
        .unwrap();
        wait(&mut ui);
        assert_eq!(
            ui.message,
            artemis_host_ui::HostStatus::PairRequired.label()
        );
        for _ in 0..4 {
            assert!(ui.graphical_page().pairing.is_none());
            assert!(ui.pending.is_none());
        }
        assert_eq!(ui.pairing_count, 0);
        assert_eq!(
            http.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }

    #[test]
    fn moving_a_host_keeps_it_selected_and_saves_the_whole_row() {
        use artemis_display::Action as Gesture;
        let home = Home::new("move-host");
        let mut ui = home.open();
        for i in 0..9 {
            ui.library
                .remember(Host {
                    hostname: "Studio".into(),
                    address: format!("pc-{i}.local"),
                    ..Default::default()
                })
                .unwrap();
        }
        ui.library
            .favorite(
                0,
                &artemis_host::App {
                    id: 7,
                    name: "Arcade".into(),
                    uuid: "game".into(),
                    server_order: 0,
                },
                true,
            )
            .unwrap();
        let mut expected = ui.library.hosts.list().to_vec();
        let page = ui.graphical_page();
        assert_eq!(page.tabs[0], "Favorites");
        let find = |label| page.rows.iter().position(|r| r.label == label).unwrap();
        let up = find("Move host up");
        let down = find("Move host down");
        assert!(page.rows[up].disabled && !page.rows[down].disabled);
        let tap = page.hit_test(500, 140 + down * 75).unwrap();
        assert_eq!(tap, Gesture::Activate(down));
        for i in 1..expected.len() {
            ui.touch(tap).unwrap();
            expected.swap(i - 1, i);
            let page = ui.graphical_page();
            assert_eq!((ui.host_index(), page.tab, page.selected), (i, i + 1, down));
            assert_eq!(ui.library.hosts.list(), expected);
            assert_eq!(page.tabs[0], "Favorites");
            assert_eq!(page.tabs[10], "Add host");
        }
        let mut page = ui.graphical_page();
        assert!(page.rows[down].disabled && !page.rows[up].disabled);
        assert_eq!(page.hit_test(120, 560), Some(Gesture::Tab(9)));
        assert_eq!(page.hit_test(500, 140 + down * 75), None);
        ui.graphical_input(A, &mut page).unwrap();
        assert_eq!(ui.host_index(), 8);
        ui.touch(Gesture::Focus(up)).unwrap();
        ui.graphical_input(A, &mut ui.page()).unwrap();
        expected.swap(8, 7);
        assert_eq!(ui.host_index(), 7);
        assert_eq!(
            ui.graphical_page().hit_test(120, 490),
            Some(Gesture::Tab(8))
        );
        assert_eq!(home.open().library.hosts.list(), expected);
    }

    #[test]
    fn graphical_controller_reaches_settings_and_yields_to_busy_cancellation() {
        let home = Home::new("sidebar");
        let mut ui = home.open();
        let controls = ui
            .graphical_page()
            .tabs
            .iter()
            .position(|s| s == "Controls & Input")
            .unwrap();
        for key in std::iter::once(LEFT).chain(std::iter::repeat_n(DOWN, controls)) {
            let mut page = ui.graphical_page();
            assert!(ui.graphical_input(key, &mut page).unwrap());
            assert!(ui.take_action().is_none());
        }
        let mut page = ui.graphical_page();
        assert_eq!(page.tab_focus, Some(controls));
        assert!(ui.graphical_input(A, &mut page).unwrap());
        assert!(matches!(
            ui.take_action(),
            Some(Action::Preferences { host: None })
        ));
        assert_eq!(ui.take_settings_tab(), Some(1));
        assert_eq!(ui.graphical_page().tab_focus, None);

        ui.start("pair", |token| {
            while !token.cancelled() {
                thread::sleep(Duration::from_millis(1));
            }
            Ok(Reply::Found(Host {
                address: "pc.local".into(),
                ..Default::default()
            }))
        })
        .unwrap();
        let mut page = ui.graphical_page();
        assert!(ui.graphical_input(LEFT, &mut page).unwrap());
        assert_eq!(ui.graphical_page().tab_focus, None);
        assert!(ui.graphical_input(B, &mut page).unwrap());
        wait(&mut ui);
        assert!(ui.library.hosts.list().is_empty());
        assert_eq!(ui.graphical_page().tab_focus, None);
    }

    #[test]
    fn keyboard_discovery_and_settings_handoff() {
        let home = Home::new("keyboard");
        let mut ui = home.open();
        assert!(ui.render().contains("No hosts found"));
        ui.input(X).unwrap();
        let Some(Action::Keyboard { title, initial }) = ui.take_action() else {
            panic!()
        };
        assert!(title.contains("address") && initial.is_empty());
        ui.text(None).unwrap();
        ui.input(X).unwrap();
        ui.take_action();
        assert!(ui.text(Some("https://pc")).is_err());
        assert!(!ui.poll());
        ui.network([10, 0, 0, 1], [255, 0, 255, 0]);
        assert!(ui.input(Y).is_err());
        ui.apply(Reply::Discovered(
            vec![DiscoveryCandidate {
                provider_id: "netbird".into(),
                ..DiscoveryCandidate::direct("peer")
            }],
            vec![],
        ))
        .unwrap();
        assert!(ui.input(A).is_err());
        assert!(ui.pending.is_none());
        ui.input(B).unwrap();
        ui.input(MINUS).unwrap();
        assert!(matches!(
            ui.take_action(),
            Some(Action::Preferences { host: None })
        ));
        assert_eq!(ui.take_profile_action(), None);
        ui.input(artemis_host_ui::keys::ZL).unwrap();
        assert!(matches!(ui.take_action(), Some(Action::About)));
        assert!(ui.input(PLUS).unwrap());
        assert!(ui
            .page()
            .confirmation
            .unwrap()
            .message
            .contains("Exit AriaNX?"));
        assert!(ui.input(PLUS).unwrap());
        assert!(ui.input(B).unwrap());
        assert!(ui.page().confirmation.is_none());
        assert!(ui.input(PLUS).unwrap());
        assert!(!ui.input(A).unwrap());
        assert!(!ui.input(u64::MAX).unwrap());
    }

    #[test]
    fn address_menu_preserves_host_and_tests_only_selected_route() {
        use artemis_host_ui::EndpointAction::*;
        let home = Home::new("address-menu");
        let mut ui = home.open();
        ui.apply(Reply::Found(Host {
            hostname: "Room".into(),
            address: "pc.local".into(),
            ..Default::default()
        }))
        .unwrap();
        let id = ui.library.hosts.list()[0].credential_id();
        for k in [R, DOWN, A, DOWN, A] {
            ui.input(k).unwrap();
        }
        assert!(matches!(ui.take_action(), Some(Action::Keyboard { .. })));
        ui.text(None).unwrap();
        assert_eq!(ui.library.hosts.list()[0].endpoints.len(), 1);
        ui.input(A).unwrap();
        ui.take_action();
        ui.text(Some("100.64.1.2")).unwrap();
        let lib = ui.library_mut();
        assert!(lib.change_endpoint(0, 0, Add, "PC.local:47989").is_err());
        lib.change_endpoint(0, 1, Label, "VPN").unwrap();
        lib.change_endpoint(0, 1, Up, "").unwrap();
        let mut reopened = home.open();
        let lib = reopened.library_mut();
        let host = &lib.hosts.list()[0];
        assert_eq!(host.credential_id(), id);
        assert_eq!(host.profile_key(""), "pc.local");
        assert_eq!(host.endpoints[0].label, "VPN");
        assert_eq!(host.connection_addresses(), ["100.64.1.2", "pc.local"]);
        let check = lib.target(0).unwrap().single_endpoint(1).unwrap();
        assert_eq!(check.pairing_address(), "pc.local");
        lib.change_endpoint(0, 0, Label, "").unwrap();
        assert!(lib.hosts.list()[0].endpoints[0].label.is_empty());
        lib.change_endpoint(0, 1, Edit, "other.local").unwrap();
        lib.change_endpoint(0, 0, Remove, "").unwrap();
        assert!(lib.change_endpoint(0, 0, Remove, "").is_err());
        assert_eq!(
            home.open().library.hosts.list()[0].connection_addresses(),
            ["other.local"]
        );
    }

    #[test]
    fn aria_link_address_is_named_and_cannot_be_edited() {
        use artemis_host_ui::EndpointAction::*;
        const USB: &str = "usb-aaaaaaaaaaaaaaa1.invalid:48589";
        let home = Home::new("usb-address");
        let mut ui = home.open();
        let mut host = Host {
            hostname: "Room".into(),
            ..Default::default()
        };
        host.add_endpoint("", USB);
        host.add_endpoint("", "pc.local");
        ui.apply(Reply::Found(host)).unwrap();
        for k in [R, DOWN, A] {
            ui.input(k).unwrap();
        }
        let rows = |ui: &Console| {
            let page = ui.page();
            page.rows
                .iter()
                .map(|r| r.label.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(rows(&ui)[0], "Preferred · Aria Link (USB)");
        assert_eq!(rows(&ui)[1], "pc.local");
        ui.input(A).unwrap();
        assert!(!rows(&ui).contains(&"Edit address".to_owned()));
        assert!(rows(&ui).contains(&"Remove address".to_owned()));
        let lib = ui.library_mut();
        assert!(lib.change_endpoint(0, 0, Edit, "other.local").is_err());
        assert_eq!(
            home.open().library.hosts.list()[0].connection_addresses(),
            [USB, "pc.local"]
        );
        let lib = ui.library_mut();
        // An outdated entry for the same PC must stay distinguishable.
        lib.change_endpoint(0, 0, Add, "usb-aaaaaaaaaaaaaaa1.invalid:47989")
            .unwrap();
        ui.input(B).unwrap();
        let names = rows(&ui);
        assert!(
            names[0].ends_with("Aria Link (USB) aaa1:48589"),
            "{names:?}"
        );
        assert!(
            names[2].ends_with("Aria Link (USB) aaa1:47989"),
            "{names:?}"
        );
        let lib = ui.library_mut();
        lib.change_endpoint(0, 2, Remove, "").unwrap();
        lib.change_endpoint(0, 0, Label, "Cable").unwrap();
        lib.change_endpoint(0, 0, Down, "").unwrap();
        lib.change_endpoint(0, 1, Remove, "").unwrap();
        assert_eq!(lib.hosts.list()[0].connection_addresses(), ["pc.local"]);
    }

    #[test]
    fn host_and_profile_shortcuts_survive_reload_and_list_changes() {
        let home = Home::new("shortcuts");
        let mut ui = home.open();
        ui.apply(Reply::Found(Host {
            hostname: "Room\x1b[2J".into(),
            address: "pc.local".into(),
            ..Default::default()
        }))
        .unwrap();
        assert!(!ui.render().contains("Room\x1b"));
        let credential = ui.library.hosts.list()[0].credential_id();
        ui.input(R).unwrap();
        ui.input(R).unwrap();
        assert!(matches!(
            ui.take_action(),
            Some(Action::Preferences { host: Some(0) })
        ));
        assert_eq!(ui.take_profile_action(), Some(ProfileAction::New));
        let lib = ui.library_mut();
        let hidden = lib.profiles.create("Hidden", None);
        let mut p = lib.profiles.get(&hidden).unwrap().clone();
        p.hidden = true;
        lib.profiles.update(p);
        lib.select_profile(0, Some(&hidden)).unwrap();
        let visible = lib.profiles.create("Last", None);
        lib.select_profile(0, Some(&visible)).unwrap();
        assert!(ui.render().contains("Last"));
        ui.input(Y).unwrap();
        ui.take_action();
        assert_eq!(ui.take_profile_action(), Some(ProfileAction::Edit));
        ui.input(L).unwrap();
        assert!(matches!(ui.take_action(),Some(Action::Keyboard{initial,..}) if initial=="Last"));
        ui.text(Some("Renamed")).unwrap();
        assert_eq!(
            home.open().library.profiles.get(&visible).unwrap().name,
            "Renamed"
        );
        ui.input(X).unwrap();
        ui.input(B).unwrap();
        assert!(ui.render().contains("Renamed"));
        ui.input(X).unwrap();
        ui.input(A).unwrap();
        assert!(home.open().library.profiles.get(&visible).is_none());
        for _ in 0..4 {
            ui.input(DOWN).unwrap();
        }
        ui.input(A).unwrap();
        assert!(
            matches!(ui.take_action(),Some(Action::Keyboard{initial,..}) if !initial.contains('\x1b'))
        );
        ui.text(Some("Studio")).unwrap();
        let reloaded = home.open();
        let saved = &reloaded.library.hosts.list()[0];
        assert_eq!(saved.hostname, "Studio");
        assert_eq!(saved.credential_id(), credential);
        ui.input(DOWN).unwrap();
        ui.input(A).unwrap();
        assert!(ui.render().contains("Delete this saved host"));
        ui.input(A).unwrap();
        assert!(home.open().library.hosts.list().is_empty());
        assert!(!ui.input(B).unwrap());
    }

    #[test]
    fn host_check_deadline_and_back_discard_late_replies() {
        let home = Home::new("check-deadline");
        let mut ui = home.open();
        for back in [false, true] {
            let (tx, rx) = std::sync::mpsc::channel();
            ui.start_host_check(move |_| {
                let _ = rx.recv_timeout(Duration::from_secs(3));
                Ok(Reply::Found(Host {
                    address: "late.local".into(),
                    ..Default::default()
                }))
            })
            .unwrap();
            if back {
                ui.input(B).unwrap();
            } else {
                *ui.pending.as_mut().unwrap().host_check.as_mut().unwrap() -=
                    Duration::from_secs(21);
            }
            assert!(ui.poll());
            assert!(ui.pending.is_none());
            assert_eq!(ui.message.contains("timed out"), !back);
            assert!(ui.start_host_check(|_| Err("duplicate".into())).is_err());
            tx.send(()).unwrap();
            ui.stop_worker();
            assert!(ui.library.hosts.list().is_empty());
        }
    }

    #[test]
    fn stalled_app_refresh_releases_the_browser_before_the_worker_returns() {
        let home = Home::new("app-refresh-deadline");
        for back in [false, true] {
            let mut ui = home.open();
            ui.browser.connected(0);
            let (tx, rx) = std::sync::mpsc::channel();
            ui.start("Loading applications...", move |_| {
                let _ = rx.recv_timeout(Duration::from_secs(5));
                Err("Late reply".into())
            })
            .unwrap();
            let pending = ui.pending.as_mut().unwrap();
            pending.reload = Reload::Required;
            if back {
                ui.touch(artemis_display::Action::Back).unwrap();
            } else {
                pending.started -= Duration::from_secs(21);
            }
            assert!(ui.poll());
            assert!(ui.pending.is_none());
            assert_eq!(ui.browser.page(), artemis_host_ui::Page::Hosts);
            assert_eq!(ui.message.contains("timed out"), !back);
            tx.send(()).unwrap();
            ui.stop_worker();
            assert!(!ui.poll());
            assert!(!ui.message.contains("Late reply"));
            assert!(ui
                .pairing_events()
                .any(|event| event.contains("App refresh")));
        }
    }

    #[test]
    fn slow_vpn_reads_have_time_to_fall_back_but_back_still_works() {
        use crate::control::{Interruptible, Transport};
        struct Timeout;
        impl Transport for Timeout {
            fn send(&self, _: &str, _: &artemis_host::Request) -> Result<Vec<u8>> {
                Err("timeout".into())
            }
        }
        for https in [false, true] {
            let request = artemis_host::Request::server_info(https, artemis_host::Route::Direct);
            for resolved in [false, true] {
                let token = Cancellation::default();
                let transport = Interruptible(&Timeout, &token);
                if resolved {
                    let _ = transport.send_resolved(
                        "https://pc:47984/serverinfo",
                        &request,
                        "100.64.1.2".parse().unwrap(),
                        None,
                    );
                } else {
                    let _ = transport.send("http://100.64.1.2:47989/serverinfo", &request);
                }
                assert!(token
                    .progress
                    .read_in_budget(Instant::now() + Duration::from_secs(21)));
            }
        }
        let home = Home::new("vpn-budget");
        let mut ui = home.open();
        let (tx, rx) = std::sync::mpsc::channel();
        ui.start("", move |_| {
            let _ = rx.recv_timeout(Duration::from_secs(3));
            Err("late".into())
        })
        .unwrap();
        let pending = ui.pending.as_mut().unwrap();
        pending.reload = Reload::Required;
        pending.started -= Duration::from_secs(21);
        let cancel = pending.cancel.clone();
        let request = artemis_host::Request::app_list(artemis_host::Route::NetBird);
        let _ = Interruptible(&Timeout, &cancel).send("", &request);
        assert!(cancel
            .progress
            .read_in_budget(Instant::now() + Duration::from_secs(21)));
        assert!(!cancel
            .progress
            .read_in_budget(Instant::now() + Duration::from_secs(26)));
        assert!(!ui.poll());
        ui.input(B).unwrap();
        assert!(ui.poll() && ui.pending.is_none());
        tx.send(()).unwrap();
    }

    #[test]
    fn quit_deadline_can_only_retire_before_the_command_is_committed() {
        let home = Home::new("quit-deadline");
        for committed in [false, true] {
            let mut ui = home.open();
            let (tx, rx) = std::sync::mpsc::channel();
            ui.start("", move |_| {
                let _ = rx.recv_timeout(Duration::from_secs(3));
                Ok(Reply::Quit(Ok(())))
            })
            .unwrap();
            let pending = ui.pending.as_mut().unwrap();
            pending.quit_check = true;
            pending.started -= Duration::from_secs(21);
            let cancel = pending.cancel.clone();
            if committed {
                cancel.commit_quit().unwrap();
                ui.input(B).unwrap();
            }
            assert_eq!(ui.retire_check(), !committed);
            assert_eq!(ui.pending.is_some(), committed);
            if !committed {
                assert!(cancel.commit_quit().is_err());
                assert!(ui.message.contains("No quit sent"));
            }
            tx.send(()).unwrap();
            if committed {
                wait(&mut ui);
            }
        }
    }

    #[test]
    fn cancellation_discards_results_and_drop_joins_worker() {
        let home = Home::new("cancel");
        let mut ui = home.open();
        let worker = |token: Cancellation| {
            while !token.cancelled() {
                thread::sleep(Duration::from_millis(1));
            }
            Ok(Reply::Found(Host {
                address: "pc.local".into(),
                ..Default::default()
            }))
        };
        ui.start("lookup", worker).unwrap();
        assert!(ui.start("duplicate", worker).is_err());
        ui.input(B).unwrap();
        wait(&mut ui);
        assert!(ui.library.hosts.list().is_empty());
        let (done, rx) = std::sync::mpsc::channel();
        ui.start("lookup", move |cancel| {
            let result = worker(cancel);
            done.send(()).unwrap();
            result
        })
        .unwrap();
        drop(ui);
        rx.try_recv().unwrap();
    }

    #[test]
    fn favorites_remain_local_without_a_pin_and_unstar_persists() {
        let home = Home::new("favorite-local");
        let mut ui = home.open();
        ui.apply(Reply::Found(Host {
            hostname: "Back".into(),
            address: "127.0.0.1:9".into(),
            ..Default::default()
        }))
        .unwrap();
        let app = App {
            id: 7,
            name: "Connect".into(),
            uuid: "ident".into(),
            server_order: 3,
        };
        ui.library.favorite(0, &app, true).unwrap();
        let mut ui = home.open();
        assert_eq!(
            ui.library.hosts.list()[0].favorites[0].uuid.as_deref(),
            Some("ident")
        );
        ui.library.settings.global.app_locale = "fr".into();
        ui.input(ZR).unwrap();
        let page = ui.page();
        assert_eq!(page.title, ui.catalog().unwrap().get("tabs/favorites"));
        assert_ne!(page.title, "Favorites");
        assert_eq!(page.rows[0].label, "Connect");
        assert_eq!(page.rows[0].detail, "Back");
        assert!(ui.render_text(false).contains("Back  /  Connect"));
        ui.input(A).unwrap();
        assert!(ui
            .page()
            .confirmation
            .unwrap()
            .message
            .contains("Back  /  Connect"));
        ui.input(A).unwrap();
        assert!(ui.pending.is_none() && ui.shortcut.is_none() && ui.action.is_none());
        assert!(ui.message.contains("Pair this host"));
        ui.input(Y).unwrap();
        assert!(!home.open().library.hosts.has_any_favorite());
        assert!(ui.page().rows[0].disabled);
        assert!(ui.input(B).unwrap());
    }

    #[test]
    fn unstar_last_tile_in_a_host_section_keeps_the_next_command_on_that_host() {
        use artemis_display::Action as Tap;
        let home = Home::new("favorite-section");
        let mut ui = home.open();
        for (i, name) in ["Desk", "TV"].iter().enumerate() {
            ui.apply(Reply::Found(Host {
                hostname: name.to_string(),
                address: format!("192.0.2.{}", i + 1),
                ..Default::default()
            }))
            .unwrap();
            for id in 1..=2 {
                ui.library
                    .favorite(
                        i,
                        &App {
                            id,
                            name: format!("Game {id}"),
                            uuid: String::new(),
                            server_order: id as usize,
                        },
                        true,
                    )
                    .unwrap();
            }
        }
        ui.input(ZR).unwrap();
        let mut page = ui.page();
        ui.touch(page.buttons(RIGHT).unwrap()).unwrap();
        assert_eq!(ui.page().selected, 1);
        let star = ui.page().hit_test(712, 166).unwrap();
        assert_eq!(star, Tap::Favorite(1));
        ui.touch(star).unwrap();
        assert_eq!(ui.page().selected, 0);
        ui.input(A).unwrap();
        assert!(ui
            .page()
            .confirmation
            .unwrap()
            .message
            .contains("Desk  /  Game 1"));
        ui.touch(Tap::Back).unwrap();
        ui.input(Y).unwrap();
        let saved = home.open();
        assert!(saved.library.hosts.list()[0].favorites.is_empty());
        assert_eq!(saved.library.hosts.list()[1].favorites.len(), 2);
        assert_eq!(ui.page().rows[ui.page().selected].detail, "TV");
        assert!(ui.pending.is_none() && ui.take_action().is_none());
    }

    #[test]
    fn host_removal_and_switching_keep_commands_on_the_visible_host() {
        use artemis_display::Action as Tap;
        let home = Home::new("host-focus");
        let mut ui = home.open();
        for (i, name) in ["Desk", "TV", "Studio"].iter().enumerate() {
            ui.apply(Reply::Found(Host {
                hostname: name.to_string(),
                address: format!("192.0.2.{}", i + 1),
                ..Default::default()
            }))
            .unwrap();
        }
        ui.input(UP).unwrap();
        assert_eq!(ui.page().selected, 1);
        ui.touch(Tap::Tab(3)).unwrap();
        ui.touch(Tap::Activate(5)).unwrap();
        ui.input(B).unwrap();
        assert_eq!(ui.page().selected, 5);
        ui.input(A).unwrap();
        ui.touch(Tap::Confirm).unwrap();
        assert_eq!(ui.page().rows[ui.page().selected].label, "Studio");
        ui.input(R).unwrap();
        ui.touch(Tap::Activate(4)).unwrap();
        assert!(
            matches!(ui.take_action(), Some(Action::Keyboard {initial,..}) if initial=="Studio")
        );
        ui.text(None).unwrap();
        ui.touch(Tap::Activate(5)).unwrap();
        ui.input(A).unwrap();
        assert_eq!(ui.page().selected, 0);
        assert_eq!(ui.page().rows[0].label, "Desk");
        ui.input(R).unwrap();
        ui.input(R).unwrap();
        assert!(matches!(
            ui.take_action(),
            Some(Action::Preferences { host: Some(0) })
        ));
        assert!(ui.pending.is_none());
    }

    #[test]
    fn stream_error_renders_and_consumes_a_fresh_tap_in_both_screen_modes() {
        use artemis_display::{Action as Tap, Frame, Mode, Renderer, Touch};
        let home = Home::new("stream-error-touch");
        let mut renderer = Renderer::default();
        for (mode, center, expected) in [
            (Mode::Handheld, (801, 443), Tap::Confirm),
            (Mode::Docked, (479, 443), Tap::Back),
        ] {
            let mut ui = home.open();
            let mut touch = Touch::default();
            // A contact already held on the old page cannot dismiss an error.
            assert_eq!(touch.sample(&mut ui.graphical_page(), Some(center)), None);
            ui.stream_failed("The host stopped sending video");
            let mut page = ui.graphical_page();
            assert_eq!(touch.sample(&mut page, None), None);
            assert_eq!(page.hit_test(30, 120), None);
            let mut frame = Frame::new(mode);
            renderer.draw(&mut frame, &page);
            let mut blank = Frame::new(mode);
            let dialog = page.confirmation.as_mut().unwrap();
            dialog.message.clear();
            dialog.accept.clear();
            dialog.cancel.clear();
            renderer.draw(&mut blank, &page);
            // Compare against the same empty panel, so a background color
            // or border alone cannot count as visible text.
            let (w, _) = mode.dimensions();
            let px = |n: usize| n * w / 1280;
            for (x, y, width, height) in [
                (332, 242, 616, 46),
                (332, 288, 616, 46),
                (344, 423, 270, 40),
                (666, 423, 270, 40),
            ] {
                assert!(
                    (px(y)..px(y + height)).any(|line| {
                        let row = (line * w + px(x)) * 4..(line * w + px(x + width)) * 4;
                        frame.rgba()[row.clone()] != blank.rgba()[row]
                    }),
                    "missing dialog text in {mode:?} at {x},{y}"
                );
            }
            let mut page = ui.graphical_page();
            assert_eq!(touch.sample(&mut page, Some(center)), None);
            let action = touch.sample(&mut page, None).unwrap();
            assert_eq!(action, expected);
            assert!(ui.touch(action).unwrap());
            assert!(ui.graphical_page().confirmation.is_none());
            assert!(ui.take_action().is_none());
        }
    }

    #[test]
    fn stream_error_owns_the_pad_touch_and_text_console_across_a_link_change() {
        use artemis_display::Action as Tap;
        let home = Home::new("stream-error");
        for dismiss in [Tap::Confirm, Tap::Back, Tap::Buttons(A), Tap::Buttons(B)] {
            let mut ui = home.open();
            ui.network([127, 0, 0, 1], [255, 0, 0, 0]);
            ui.apply(Reply::Found(Host {
                address: "127.0.0.1:9".into(),
                ..Default::default()
            }))
            .unwrap();
            ui.watched = Some((0, ui.library.target(0).unwrap()));
            ui.stream_failed("Video\x1b device failed");
            ui.network([0; 4], [0; 4]);
            assert!(ui.pending.is_none() && ui.watched.is_none());
            ui.error("Unrelated background notice");
            assert!(ui.render().contains("Video device failed"));
            let page = ui.graphical_page();
            let dialog = page.confirmation.unwrap();
            assert!(dialog.message.contains("Video device failed"));
            assert!(dialog.accept.starts_with("A ") && dialog.cancel.starts_with("B "));
            for action in [
                Tap::Activate(0),
                Tap::Favorite(0),
                Tap::Tab(1),
                Tap::Buttons(Y),
            ] {
                assert!(ui.touch(action).unwrap());
                assert!(ui.page().confirmation.is_some());
            }
            assert!(ui.touch(dismiss).unwrap());
            assert!(ui.page().confirmation.is_none());
            assert!(ui.take_action().is_none() && ui.pending.is_none());
            assert_eq!(ui.browser.page(), artemis_host_ui::Page::Hosts);
        }
        let mut ui = home.open();
        ui.stream_failed("Audio device failed");
        assert!(ui.input(PLUS | A).unwrap());
        assert!(ui.pending.is_none());
    }

    fn exercise_stream_return(ui: &mut Console) {
        use artemis_display::Action as Tap;
        let key = ui.library.hosts.list()[0].credential_id();
        let app = &ui.apps.as_ref().unwrap().apps[0];
        let mut cache = artemis_display::box_art::Cache::new(ui.library.home());
        let png = include_bytes!("../../../../resources/img/moonlight_96.png");
        assert!(cache
            .load(&key, app, |_| Ok::<_, ()>(png.to_vec()))
            .art
            .is_some());
        ui.graphical_page();
        let deadline = Instant::now() + Duration::from_secs(3);
        while !ui.poll_art() {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(2));
        }
        let before = ui.graphical_page();
        let pixels = before.rows[before.selected].art.as_ref().unwrap().pixels();
        assert_eq!(ui.browser.query(), "Desk");
        assert_eq!(before.rows[before.selected].label, "Desktop");
        ui.input(A).unwrap();
        ui.input(A).unwrap();
        assert!(matches!(ui.take_action(), Some(Action::Launch { .. })));

        // The first browser draw after playback can precede the host's reply.
        ui.refresh().unwrap();
        let loading = ui.graphical_page();
        assert_eq!(loading.tabs, before.tabs);
        assert!(loading.layout == artemis_display::Layout::Grid);
        assert_eq!(loading.selected, before.selected);
        assert_eq!(loading.rows[loading.selected].label, "Desktop");
        assert!(!loading.rows[loading.selected].running);
        assert!(std::ptr::eq(
            pixels,
            loading.rows[loading.selected]
                .art
                .as_ref()
                .unwrap()
                .pixels()
        ));
        assert!(!ui.poll_art());
        assert!(loading.footer.contains("Loading applications"));
        assert!(!ui.art.pending());
        ui.touch(Tap::Activate(loading.selected)).unwrap();
        ui.input(A).unwrap();
        ui.input(MINUS).unwrap();
        assert!(ui.page().confirmation.is_none() && ui.take_action().is_none());

        wait(ui);
        assert_eq!(ui.browser.query(), "Desk");
        let fresh = ui.page();
        assert_eq!(fresh.tabs, before.tabs);
        assert_eq!(fresh.selected, before.selected);
        assert!(fresh.rows[fresh.selected].running);
        assert!(ui.take_action().is_none());
    }

    // The loopback server expects one new pinned snapshot per dismissal,
    // irrespective of the arrival order of any pre-failure app reply.
    fn exercise_stream_error(ui: &mut Console) {
        enum ReplyTiming {
            NoReply,
            BeforeDismissal,
            AfterDismissal,
        }
        use ReplyTiming::*;
        for (timing, dismiss) in [(NoReply, A), (BeforeDismissal, B), (AfterDismissal, A)] {
            if !matches!(timing, NoReply) {
                let live = ui.apps.as_ref().unwrap();
                let mut fresh = Box::new(Applications {
                    host: live.host.clone(),
                    apps: live.apps.clone(),
                    identity: live.identity.clone(),
                });
                fresh.apps[0].name = "Obsolete".into();
                ui.start("Loading applications...", move |_| {
                    Ok(Reply::Apps(0, fresh))
                })
                .unwrap();
                ui.pending.as_mut().unwrap().reload = Reload::Manual;
                ui.touch(artemis_display::Action::Activate(1)).unwrap();
                ui.touch(artemis_display::Action::Confirm).unwrap();
                assert!(matches!(
                    ui.pending.as_ref().unwrap().reload,
                    Reload::Queued(_)
                ));
            }
            // Pretend a stream of the first app just ran.
            ui.launched = Some(Relaunch {
                host: 0,
                identity: ui.library.hosts.list()[0].credential_id(),
                app: ui.apps.as_ref().unwrap().apps[0].clone(),
                input_only: false,
            });
            ui.stream_failed("Video stopped arriving");
            assert!(ui.page().confirmation.unwrap().accept.contains("Retry"));
            if matches!(timing, BeforeDismissal) {
                wait(ui);
            }
            if !matches!(timing, AfterDismissal) {
                assert!(ui.pending.is_none());
                assert!(!ui.poll());
            }
            assert!(ui.page().confirmation.is_some());
            assert!(ui.render().contains("Video stopped arriving"));
            assert_eq!(ui.browser.page(), artemis_host_ui::Page::Applications);
            assert_eq!(ui.apps.as_ref().unwrap().apps[0].name, "Desktop");
            ui.input(dismiss).unwrap();
            assert!(ui.page().confirmation.is_none());
            assert!(ui.take_action().is_none() && ui.pending.is_some());
            wait(ui);
            assert!(ui.page().confirmation.is_none());
            // Retry starts the same app again; Back only reloads the list.
            assert_eq!(
                matches!(ui.take_action(), Some(Action::Launch { .. })),
                dismiss == A
            );
            assert_eq!(ui.apps.as_ref().unwrap().apps[0].name, "Desktop");
        }
    }

    fn exercise_authenticated_profile(live: &Applications) {
        let home = Home::new("authenticated-profile");
        let mut ui = home.open();
        let saved = Host {
            address: "127.0.0.1:1".into(),
            remote_address: live.host.address().to_string(),
            ..Default::default()
        };
        ui.library.remember(saved.clone()).unwrap();
        let mut named = Profile {
            aspect_ratio: artemis_settings::AspectRatio::Standard,
            resolution_height: 720,
            keyboard_type_override: true,
            ..Default::default()
        };
        named.set_fsr_preset(2);
        let id = ui.library.profiles.create("Paired preset", Some(&named));
        let mac = &live.host.info().mac;
        ui.library.profiles.select_for_host(mac, &id);
        assert_eq!(ui.profile_key(0).unwrap(), saved.address);
        ui.apply(Reply::Apps(
            0,
            Box::new(Applications {
                host: live.host.clone(),
                apps: live.apps.clone(),
                identity: live.identity.clone(),
            }),
        ))
        .unwrap();
        assert_eq!(ui.profile_key(0).unwrap(), mac);
        assert!(ui.render().contains("Paired preset"));
        assert!(ui.page().title.contains("Paired preset"));
        ui.input(A).unwrap();
        ui.input(A).unwrap();
        let Some(Action::Launch { host, profile, .. }) = ui.take_action() else {
            panic!("{}", ui.render());
        };
        assert_eq!(profile.id, id);
        assert_eq!(profile.dimensions(1280, 720), (960, 720));
        assert_eq!((profile.upscaling_mode, profile.fsr_preset), (2, 2));
        let pending = ui.live_settings(&host, &profile).unwrap();
        ui.library.profiles.select_for_host(mac, "");
        assert!(pending.save(&mut ui.library).is_err());
        assert!(ui.live_settings(&host, &profile).is_err());
        assert_eq!(ui.profile_key(0).unwrap(), saved.address);
        ui.library.forget(0).unwrap();
        ui.library
            .remember(Host {
                remote_address: String::new(),
                ..saved
            })
            .unwrap();
        assert!(ui.profile_key(0).is_err());
        assert!(ui.live_settings(&host, &profile).is_err());
    }

    #[test]
    fn pinned_app_browser_launch_qr_and_quit_on_loopback() {
        use crate::credentials;
        use rustls::{
            pki_types::{pem::PemObject, CertificateDer, PrivateKeyDer},
            ServerConfig, ServerConnection, StreamOwned,
        };
        use std::{
            io::{BufRead, BufReader, Read, Write},
            net::{TcpListener, TcpStream},
            sync::Arc,
        };
        fn accept(listener: &TcpListener) -> TcpStream {
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                if let Ok((s, _)) = listener.accept() {
                    s.set_nonblocking(false).unwrap();
                    s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
                    return s;
                }
                assert!(Instant::now() < deadline);
                thread::sleep(Duration::from_millis(2));
            }
        }
        fn respond(mut socket: impl Read + Write, path: &str, xml: &str) {
            let mut lines = BufReader::new(&mut socket)
                .lines()
                .map(|line| line.unwrap());
            assert!(lines.next().unwrap().starts_with(&format!("GET /{path}?")));
            while !lines.next().unwrap().is_empty() {}
            write!(
                socket,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{xml}",
                xml.len()
            )
            .unwrap();
            socket.flush().unwrap();
        }
        let home = Home::new("loopback");
        let mut ui = home.open();
        let http = TcpListener::bind("127.0.0.1:0").unwrap();
        let https = TcpListener::bind("127.0.0.1:0").unwrap();
        http.set_nonblocking(true).unwrap();
        https.set_nonblocking(true).unwrap();
        ui.apply(Reply::Found(Host {
            address: http.local_addr().unwrap().to_string(),
            mac: "00:01:02:03:04:05".into(),
            ..Default::default()
        }))
        .unwrap();
        let dir = home
            .0
            .join("key")
            .join(ui.library.hosts.list()[0].credential_id());
        let id = credentials::load_or_create(&dir).unwrap();
        let cert = CertificateDer::from_pem_slice(id.cert_pem()).unwrap();
        credentials::save_pin(&dir, &cert).unwrap();
        let key = PrivateKeyDer::from_pem_slice(id.key_pem()).unwrap();
        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let config = Arc::new(
            ServerConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_no_client_auth()
                .with_single_cert(vec![cert], key)
                .unwrap(),
        );
        let server = thread::spawn(move || {
            let tls = || {
                StreamOwned::new(
                    ServerConnection::new(config.clone()).unwrap(),
                    accept(&https),
                )
            };
            let info = include_str!("../../host/tests/server.xml")
                .replace("47984", &https.local_addr().unwrap().port().to_string());
            // Opening Host options passively checks both serverinfo responses.
            respond(accept(&http), "serverinfo", &info);
            respond(tls(), "serverinfo", &info);
            // Explicit Add verifies the responding endpoint with the old pin.
            respond(accept(&http), "serverinfo", &info);
            respond(tls(), "serverinfo", &info);
            let apps = r#"<root status_code="200"><App><ID>7</ID><AppTitle>Desktop</AppTitle></App></root>"#;
            for (round, game) in [7, 7, 7, 7, 7, 7, 7, 8, 8, 7, 7, 7, 7, 0, 7, 0, 0, 0]
                .into_iter()
                .enumerate()
            {
                let data = info.replace("0</currentgame>", &format!("{game}</currentgame>"));
                // The pinned session still reports the original app. The
                // catalog now assigns its ID and title to a different UUID.
                let data = if round == 3 {
                    data.replace(
                        "</root>",
                        "<currentgameuuid>original</currentgameuuid></root>",
                    )
                } else {
                    data
                };
                respond(accept(&http), "serverinfo", &data);
                if round == 1 {
                    // A valid TLS certificate alone is not pairing consent.
                    respond(
                        tls(),
                        "serverinfo",
                        &data.replace("1</PairStatus>", "0</PairStatus>"),
                    );
                    continue;
                }
                respond(tls(), "serverinfo", &data);
                match round {
                    0 => {
                        let catalog = apps.replace("</App>", "<UUID>replacement</UUID></App>");
                        respond(tls(), "applist", &catalog);
                        // Sleep then wake: authenticated reads only. A launch,
                        // resume or cancel request fails the fixture.
                        respond(accept(&http), "serverinfo", &data);
                        respond(tls(), "serverinfo", &data);
                        respond(tls(), "applist", &catalog);
                    }
                    2 => respond(
                        tls(),
                        "applist",
                        &apps.replace("</App>", "<UUID>replacement</UUID></App>"),
                    ),
                    3 | 5 | 7 => (), // Reused ID, changed session UUID or ID. No /cancel.
                    // Reassigned ID without a session UUID. No /cancel.
                    10 => respond(tls(), "applist", &apps.replace("Desktop", "Other")),
                    12 => {
                        respond(tls(), "applist", apps);
                        respond(tls(), "serverinfo", &data);
                        respond(
                            tls(),
                            "cancel",
                            r#"<root status_code="200"><cancel>1</cancel></root>"#,
                        );
                    }
                    _ => respond(tls(), "applist", apps),
                }
            }
            http
        });
        let initial = ui.library.hosts.list()[0].clone();
        ui.network([127, 0, 0, 1], [255, 0, 0, 0]);
        ui.input(R).unwrap();
        assert!(ui.pending.is_some());
        wait(&mut ui);
        assert_eq!(ui.message, "Ready");
        assert_eq!(ui.page().rows[0].detail, initial.address);
        assert!(ui.apps.is_none() && ui.action.is_none());
        assert_eq!(ui.library.hosts.list()[0], initial);
        ui.input(B).unwrap();
        ui.input(X).unwrap();
        ui.take_action();
        let input = format!("{}, 127.0.0.1:9", initial.address);
        ui.text(Some(&input)).unwrap();
        wait(&mut ui);
        assert!(ui.message.starts_with("Host address saved"));
        assert_eq!(
            home.open().library.hosts.list()[0].connection_addresses()[1],
            "127.0.0.1:9"
        );
        // Leave only the responding route for the subsequent revoked pairing test.
        ui.library.forget(0).unwrap();
        ui.library.remember(initial).unwrap();
        assert!(ui.library.target(0).unwrap().has_pin().unwrap());
        // Auto-connect must finish before the single pinned shortcut lookup.
        // A cancelled wait must never consume a request on the mock server.
        let args = format!(
            "/switch/AriaNX/AriaNX.nro\0--ip={}\0--appid=7\0",
            ui.library.hosts.list()[0].address
        );
        ui.library.mesh.set_pending_for_test(true);
        for path in [
            "sdmc:/switch/AriaNX-Rust/AriaNX-Rust.nro",
            "/switch/Artemis-NX/Artemis-NX.nro",
            "/switch/Artemis-Switch/Artemis-Switch.nro",
            "sdmc:/switch/AriaNX/../AriaNX-Rust/AriaNX-Rust.nro",
            "/switch/AriaNX-0123456789abcdef-7/AriaNX-0123456789abcdef-7.nro",
        ] {
            let foreign = args.replacen("/switch/AriaNX/AriaNX.nro", path, 1);
            ui.launch_args(foreign.as_bytes()).unwrap();
            assert!(ui.shortcut.is_none() && ui.executable().is_none(), "{path}");
        }
        ui.launch_args(args.as_bytes()).unwrap();
        assert!(ui.shortcut.is_some() && ui.pending.is_none());
        assert!(!ui.poll());
        assert_eq!(
            ui.executable(),
            Some(Path::new("sdmc:/switch/AriaNX/AriaNX.nro"))
        );
        ui.input(B).unwrap();
        assert!(ui.shortcut.is_none());
        ui.library.mesh.set_pending_for_test(false);
        assert!(!ui.poll());
        ui.library.settings.global.stream_encryption = true;
        let id = ui.library.profiles.create("App profile", None);
        ui.library.select_profile(0, Some(&id)).unwrap();
        ui.library.mesh.set_pending_for_test(true);
        ui.launch_args(args.as_bytes()).unwrap();
        ui.library.mesh.set_pending_for_test(false);
        assert!(ui.poll());
        wait(&mut ui);
        let mut launch = ui.take_action().unwrap();
        assert!(launch.needs_video_window(true));
        assert!(!launch.needs_video_window(false));
        let Action::Launch { input_only, .. } = &mut launch else {
            unreachable!()
        };
        *input_only = true;
        assert!(!launch.needs_video_window(true));
        assert!(!launch.needs_video_window(false));
        drop(launch);
        ui.on_wake();
        assert!(ui.network_available());
        assert!(!ui.poll(), "never reconnect using pre-sleep Wi-Fi");
        ui.network([0; 4], [0; 4]);
        assert!(ui.apps.is_none() && ui.reconnecting());
        let later = Instant::now() + Duration::from_secs(180);
        assert!(!ui.reconnect_after_wake(later));
        assert!(ui.pending.is_none());
        if let Some(dir) = std::env::var_os("ARIA_TEST_PREVIEWS") {
            use artemis_display::{Frame, Mode, Renderer};
            let waiting = ui.message.clone();
            for (mode, name, message) in [
                (Mode::Handheld, "wake-720.png", waiting.as_str()),
                (Mode::Docked, "wake-1080.png", waiting.as_str()),
                (
                    Mode::Handheld,
                    "wake-failed-720.png",
                    "Host unavailable.    Y  Retry    B  Cancel",
                ),
                (
                    Mode::Handheld,
                    "quit-first-720.png",
                    "Another app is running. Press - to quit it first.",
                ),
            ] {
                ui.message = message.into();
                let mut frame = Frame::new(mode);
                Renderer::default().draw(&mut frame, &ui.graphical_page());
                frame
                    .write_png(fs::File::create(Path::new(&dir).join(name)).unwrap())
                    .unwrap();
            }
            ui.message = waiting;
        }
        // Leading with the key is what draws it as a button glyph.
        assert_eq!(ui.page().footer, "B  Cancel       Waiting for Wi-Fi...");
        assert!(ui.page().rows.iter().all(|row| !row.running));
        ui.input(A).unwrap();
        assert!(ui.take_action().is_none());
        assert!(!ui.poll());
        ui.network([127, 0, 0, 1], [255, 0, 0, 0]);
        assert!(ui.poll());
        assert!(ui
            .page()
            .footer
            .starts_with("B  Cancel       Connecting to "));
        wait(&mut ui);
        assert!(ui.wake_host.is_none() && ui.take_action().is_none());
        assert!(ui.render().contains("Resume"), "{}", ui.render());
        ui.input(X).unwrap();
        assert!(home.open().library.hosts.list()[0].is_favorite(7));
        // favorite_tab.cpp launches the selected app on its own saved host.
        ui.input(B).unwrap();
        ui.input(A).unwrap(); // Disconnect?
        ui.input(ZR).unwrap();
        ui.input(A).unwrap();
        assert!(ui.pending.is_none());
        ui.input(A).unwrap();
        wait(&mut ui);
        assert!(ui.render().contains("Pairing required"));
        assert!(ui.apps.is_none() && ui.take_action().is_none() && ui.shortcut.is_none());
        assert_eq!(ui.browser.page(), artemis_host_ui::Page::Favorites);
        ui.input(A).unwrap();
        ui.input(A).unwrap();
        wait(&mut ui);
        let Some(Action::Launch { app, profile, .. }) = ui.take_action() else {
            panic!("{}", ui.render())
        };
        assert_eq!(app.name, "Desktop");
        assert_eq!(profile.name, "App profile");
        ui.input(artemis_host_ui::keys::ZL).unwrap();
        ui.take_action();
        ui.text(Some("Desk")).unwrap();
        ui.input(A).unwrap();
        assert!(ui.take_action().is_none());
        ui.input(A).unwrap();
        let Some(Action::Launch {
            host,
            app,
            profile,
            encrypted,
            input_only,
        }) = ui.take_action()
        else {
            panic!("{}", ui.render())
        };
        assert_eq!(host.info().current_game, 7);
        assert_eq!(app.id, 7);
        assert_eq!(profile.id, id);
        assert!(encrypted && !input_only);
        assert_eq!(app.uuid, "replacement");
        ui.quit_after_stream(7, "original".into()).unwrap();
        wait(&mut ui);
        assert!(ui.render().contains("Running app changed"));
        ui.quit_after_stream(7, "old session".into()).unwrap();
        wait(&mut ui);
        assert!(ui.render().contains("Running app changed"));
        ui.library.settings.global.show_host_web_config = true;
        ui.input(RIGHT).unwrap();
        let page = ui.page();
        assert!(page
            .rows
            .iter()
            .any(|r| r.disabled && r.label == "Host integration"));
        assert!(page
            .rows
            .iter()
            .any(|r| r.disabled && r.label.contains("GameStream")));
        assert!(ui.render().contains("Host integration"));
        ui.input(A).unwrap();
        assert!(
            matches!(ui.take_action(),Some(Action::Web(url)) if url.starts_with("https://127.0.0.1:"))
        );
        ui.error("Web unavailable");
        assert!(ui.render().contains("https://127.0.0.1:"));
        ui.input(B).unwrap();
        ui.input(B).unwrap();
        ui.input(MINUS).unwrap();
        ui.input(A).unwrap();
        wait(&mut ui);
        assert!(ui.render().contains("Running app changed"));
        assert_eq!(ui.apps.as_ref().unwrap().host.info().current_game, 8);
        ui.input(Y).unwrap();
        assert_eq!(ui.message, "Loading applications...");
        ui.input(RIGHT).unwrap();
        assert_eq!(ui.browser.page(), artemis_host_ui::Page::HostSettings);
        ui.input(LEFT).unwrap();
        ui.input(Y).unwrap(); // Do not issue a second manual refresh.
        wait(&mut ui);
        assert!(ui.render().contains("Search  Desk"));
        {
            // A refresh can finish after Minus but before confirmation.
            // Neither a missing currentgameuuid nor reuse of the ID allows
            // the dialog to quit the replacement application.
            let mut cached = home.open();
            let live = ui.apps.as_ref().unwrap();
            let copy = || {
                Box::new(Applications {
                    host: live.host.clone(),
                    apps: live.apps.clone(),
                    identity: live.identity.clone(),
                })
            };
            cached.watched = Some((0, cached.library.target(0).unwrap()));
            cached.apply(Reply::Apps(0, copy())).unwrap();
            let mut replacement = copy();
            replacement.apps[0].name = "Other app".into();
            cached
                .start("Loading applications...", move |_| {
                    Ok(Reply::Apps(0, replacement))
                })
                .unwrap();
            cached.pending.as_mut().unwrap().reload = Reload::Manual;
            cached.input(MINUS).unwrap();
            wait(&mut cached);
            assert!(cached.render().contains("Quit Desktop?"));
            cached.input(A).unwrap();
            assert!(cached.pending.is_none());
            assert!(cached.render().contains("changed"));
        }
        ui.input(MINUS).unwrap();
        ui.input(A).unwrap();
        wait(&mut ui);
        assert!(ui.render().contains("Application changed"));
        ui.input(MINUS).unwrap();
        ui.input(A).unwrap();
        wait(&mut ui);
        exercise_stream_return(&mut ui);
        exercise_stream_error(&mut ui);
        let silent_host = server.join().unwrap();
        assert!(ui.render().contains("Desktop"));
        assert!(!ui.render().contains("Resume"));
        let live = ui.apps.as_ref().unwrap();
        let copy = || {
            Box::new(Applications {
                host: live.host.clone(),
                apps: live.apps.clone(),
                identity: live.identity.clone(),
            })
        };
        // A previous cancelled check may still be unwinding after playback.
        {
            let mut cached = home.open();
            cached.apply(Reply::Apps(0, copy())).unwrap();
            let (tx, rx) = std::sync::mpsc::channel();
            cached.retiring_check = Some((
                "PC check",
                thread::spawn(move || {
                    let _ = rx.recv_timeout(Duration::from_secs(3));
                    Err("late".into())
                }),
            ));
            assert!(cached
                .quit_after_stream(live.apps[0].id, String::new())
                .is_err());
            tx.send(()).unwrap();
            assert!(cached.apps.is_none() && cached.watched.is_none());
        }
        // A stalled quit preflight must be cancellable before /cancel.
        for back in [false, true] {
            let mut cached = home.open();
            cached.apply(Reply::Apps(0, copy())).unwrap();
            cached
                .quit_after_stream(live.apps[0].id, String::new())
                .unwrap();
            let _socket = accept(&silent_host);
            assert!(cached.message.contains("B  Cancel"));
            let page = cached.graphical_page();
            assert_eq!(page.footer, "B  Cancel       Checking the running app...");
            if back {
                cached.input(B).unwrap();
            } else {
                cached.pending.as_mut().unwrap().started -= Duration::from_secs(21);
            }
            assert!(cached.poll());
            assert!(cached.apps.is_none() && cached.pending.is_none());
            assert_eq!(cached.message.contains("No quit sent"), !back);
        }
        // Accept the connection but never answer the post-stream request.
        for back in [false, true] {
            let mut cached = home.open();
            cached.apply(Reply::Apps(0, copy())).unwrap();
            cached.refresh().unwrap();
            let _socket = accept(&silent_host);
            assert_eq!(cached.graphical_page().tabs[0], "Applications");
            if back {
                cached.input(B).unwrap();
            } else {
                cached.pending.as_mut().unwrap().started -= Duration::from_secs(21);
            }
            assert!(cached.poll());
            assert_eq!(cached.message.contains("timed out"), !back);
            assert!(cached.apps.is_none() && cached.watched.is_none() && cached.pending.is_none());
            let page = cached.graphical_page();
            assert_eq!(cached.browser.page(), artemis_host_ui::Page::HostOptions);
            assert_eq!(page.rows[0].label, "Connect");
        }
        drop(silent_host);
        exercise_authenticated_profile(live);
        exercise_connection_test_override(live);
        // Simulate a cached grid while a refresh result is waiting in the
        // worker. Confirmation must never retarget a new or disappeared app.
        for variant in [
            "current",
            "renamed",
            "removed",
            "cancelled",
            "cancelled-failed",
            "network",
        ] {
            let mut cached = home.open();
            cached.watched = Some((0, cached.library.target(0).unwrap()));
            cached.apply(Reply::Apps(0, copy())).unwrap();
            let mut fresh = copy();
            match variant {
                "renamed" => fresh.apps[0].name = "Replacement".into(),
                "removed" => fresh.apps.clear(),
                _ => (),
            }
            cached
                .start("Loading applications", move |_| {
                    if variant == "cancelled-failed" {
                        return Err("Refresh failed".into());
                    }
                    Ok(Reply::Apps(0, fresh))
                })
                .unwrap();
            cached.pending.as_mut().unwrap().reload = Reload::Manual;
            cached.input(artemis_host_ui::keys::ZL).unwrap();
            assert!(matches!(
                cached.take_action(),
                Some(Action::Keyboard { .. })
            ));
            cached.text(Some("Desk")).unwrap();
            cached.touch(artemis_display::Action::Activate(1)).unwrap();
            cached.touch(artemis_display::Action::Confirm).unwrap();
            assert!(matches!(
                cached.pending.as_ref().unwrap().reload,
                Reload::Queued(_)
            ));
            assert!(cached.take_action().is_none());
            match variant {
                "network" => cached.network([10, 0, 0, 5], [255, 255, 255, 0]),
                "cancelled" => {
                    cached.input(B).unwrap();
                }
                "cancelled-failed" => {
                    cached.touch(artemis_display::Action::Back).unwrap();
                }
                _ => (),
            }
            wait(&mut cached);
            assert_eq!(
                matches!(cached.take_action(), Some(Action::Launch { .. })),
                variant == "current"
            );
            if variant == "cancelled" {
                assert_eq!(cached.browser.page(), artemis_host_ui::Page::Applications);
                assert_eq!(cached.browser.query(), "Desk");
                assert!(cached.apps.is_some() && cached.watched.is_some());
            }
            if variant == "cancelled-failed" {
                assert_eq!(cached.browser.page(), artemis_host_ui::Page::Hosts);
                assert_eq!(cached.message, "Refresh failed");
                assert!(cached.apps.is_none() && cached.watched.is_none());
            }
            if matches!(variant, "removed" | "renamed") {
                assert!(cached.message.contains("changed"));
                assert!(!cached.render().contains("Desktop"));
            }
        }
        // Reusing the same list index for another user cannot publish the
        // first user's apps, web config or launch request.
        for link_change in [true, false] {
            let mut stale = home.open();
            stale.watched = Some((0, stale.library.target(0).unwrap()));
            stale.apply(Reply::Apps(0, copy())).unwrap();
            if link_change {
                stale.network([10, 0, 0, 5], [255, 255, 255, 0]);
                stale.touch(artemis_display::Action::Activate(0)).unwrap();
                assert!(stale.pending.is_none());
            } else {
                let old = stale.library.hosts.list()[0].clone();
                stale.library.hosts.remove(&old);
                stale
                    .library
                    .hosts
                    .upsert(Host {
                        address: "10.0.0.6".into(),
                        ..Default::default()
                    })
                    .unwrap();
                stale.input(A).unwrap();
            }
            assert!(stale.apps.is_none() && stale.take_action().is_none());
            assert_eq!(stale.browser.page(), artemis_host_ui::Page::Hosts);
        }
        // A failed refresh after the mock host closed cannot leave a
        // selectable, stale Desktop row behind.
        ui.input(Y).unwrap();
        wait(&mut ui);
        assert!(ui.apps.is_none() && ui.take_action().is_none());
    }

    fn exercise_connection_test_override(live: &Applications) {
        use crate::control::ConnectionTestResult;
        use artemis_host::connection_test::{recommend_bitrate, BandwidthOutcome, LatencySummary};

        let home = Home::new("connection-test-override");
        let mut ui = home.open();
        let saved = Host {
            hostname: "DeskPC".into(),
            address: live.host.address().to_string(),
            ..Default::default()
        };
        ui.library.remember(saved).unwrap();
        ui.library.settings.stream.bitrate_kbps = 40_000;
        ui.library.settings.save(ui.library.home()).unwrap();
        let settings_before = artemis_settings::Settings::load(ui.library.home()).unwrap();

        let connect = |ui: &mut Console| {
            ui.watched = Some((0, ui.library.target(0).unwrap()));
            ui.apply(Reply::Apps(
                0,
                Box::new(Applications {
                    host: live.host.clone(),
                    apps: live.apps.clone(),
                    identity: live.identity.clone(),
                }),
            ))
            .unwrap();
        };
        connect(&mut ui);

        let credential_id = ui.library.hosts.list()[0].credential_id();
        let profile_key = ui.profile_key(0).unwrap().to_owned();
        let address = live.host.address().to_string();
        let stream_address = live.host.stream_address().to_owned();
        let route = live.host.route();
        let make_outcome = |bandwidth, rec| {
            Box::new(ConnectionTestOutcome {
                host_index: 0,
                credential_id: credential_id.clone(),
                address: address.clone(),
                stream_address: stream_address.clone(),
                route,
                profile_key: profile_key.clone(),
                profile_id: String::new(),
                result: ConnectionTestResult {
                    latency: LatencySummary {
                        sent: 10,
                        succeeded: 9,
                        failed: 1,
                        avg_ms: Some(4.2),
                        jitter_ms: Some(1.3),
                        loss_percent: Some(10.0),
                    },
                    bandwidth,
                    configured_kbps: 40_000,
                    recommendation: rec,
                },
            })
        };

        // 0. Progress messages use cancel-first footer with no duplicate B hint.
        ui.message = "Checking connection... 6 / 10    B  Cancel".into();
        assert_eq!(
            ui.page().footer,
            "B  Cancel       Checking connection... 6 / 10"
        );
        ui.library.settings.global.app_locale = "de".into();
        assert!(ui.page().footer.starts_with("B  "));
        assert!(ui.page().footer.contains("6 / 10"));
        assert!(!ui.page().footer.contains("B  Cancel"));
        ui.library.settings.global.app_locale = "en-US".into();
        ui.message.clear();

        // 1. Unsupported host: all rows fit in one viewport (<= LIST_SLOTS), never offers "Use for next stream".
        ui.apply(Reply::ConnectionTest(make_outcome(
            BandwidthOutcome::Unsupported,
            None,
        )))
        .unwrap();
        let page = ui.graphical_page();
        assert!(page.title.contains("Connection test"));
        assert!(page.rows.len() <= artemis_display::LIST_SLOTS);
        assert!(page.footer.starts_with("B  Back"));
        assert_eq!(page.visible_rows(), 0..page.rows.len());
        let visible = &page.rows[page.visible_rows()];
        assert!(visible.iter().any(|r| r.label == "Host response"
            && r.detail.contains("4.2 ms")
            && r.detail.contains("1.3 ms")));
        assert!(!visible.iter().any(|r| r.label == "Use for next stream"));
        assert!(ui
            .render_text(false)
            .contains("does not offer a bandwidth test"));
        // PLUS does not open an invisible exit prompt while viewing results.
        ui.input(PLUS).unwrap();
        assert!(!ui.exit_prompt);
        ui.input(B).unwrap();
        assert!(ui.connection_test.is_none());

        // 2. Below-floor host (< 2.0 Mbps): all rows including warning and actions fit in visible_rows().
        ui.apply(Reply::ConnectionTest(make_outcome(
            BandwidthOutcome::Measured {
                mbps: 1.5,
                bytes: 512 * 1024,
                elapsed_ms: 2730,
                short_sample: false,
            },
            recommend_bitrate(40_000, 1.5),
        )))
        .unwrap();
        let page = ui.graphical_page();
        assert!(page.rows.len() <= artemis_display::LIST_SLOTS);
        assert_eq!(page.visible_rows(), 0..page.rows.len());
        let visible = &page.rows[page.visible_rows()];
        assert!(visible.iter().any(|r| r.label == "Host response"));
        assert!(visible.iter().any(|r| r.label.contains("below 2.0 Mbps")));
        assert!(visible.iter().any(|r| r.label == "Use for next stream"));
        // Below-floor at 2.0 Mbps configured must NOT display contradictory "Current bitrate fits".
        let mut at_floor = make_outcome(
            BandwidthOutcome::Measured {
                mbps: 1.5,
                bytes: 512 * 1024,
                elapsed_ms: 2730,
                short_sample: false,
            },
            recommend_bitrate(2_000, 1.5),
        );
        at_floor.result.configured_kbps = 2_000;
        ui.apply(Reply::ConnectionTest(at_floor)).unwrap();
        let floor_page = ui.graphical_page();
        assert!(!floor_page
            .rows
            .iter()
            .any(|r| r.detail.contains("Current bitrate fits")));
        assert!(floor_page
            .rows
            .iter()
            .any(|r| r.label.contains("below 2.0 Mbps")));
        // Non-ASCII locales (ja/ko/ru/zh) fall back to readable ASCII English in libnx console mode.
        ui.library.settings.global.app_locale = "ja".into();
        let console_ja = ui.render_text(true);
        assert!(console_ja.contains("Connection test"));
        assert!(console_ja.contains("Test again"));
        assert!(!console_ja.contains("????"));
        ui.library.settings.global.app_locale = "en-US".into();
        ui.input(B).unwrap();

        // 3. Supported Rubylight result: both analog sticks navigate, and "Use for next stream" applies once.
        ui.apply(Reply::ConnectionTest(make_outcome(
            BandwidthOutcome::Measured {
                mbps: 25.0,
                bytes: 4 * 1024 * 1024,
                elapsed_ms: 1342,
                short_sample: false,
            },
            recommend_bitrate(40_000, 25.0),
        )))
        .unwrap();
        let page = ui.graphical_page();
        assert!(page.rows.len() <= artemis_display::LIST_SLOTS);
        assert_eq!(page.visible_rows(), 0..page.rows.len());
        let visible = &page.rows[page.visible_rows()];
        assert!(visible.iter().any(|r| r.label == "Use for next stream"));
        // Left stick down (DOWN << 4) moves to "Test again"; right stick up (UP << 8) moves back to "Use for next stream".
        let initial_selected = page.selected;
        ui.input(DOWN << 4).unwrap();
        assert_eq!(ui.page().selected, initial_selected + 1);
        ui.input(UP << 8).unwrap();
        assert_eq!(ui.page().selected, initial_selected);

        // Verify non-English localization renders without leaving English UI literals.
        ui.library.settings.global.app_locale = "de".into();
        let de_page = ui.page();
        assert!(de_page.title.starts_with("Verbindungstest"));
        assert!(de_page
            .rows
            .iter()
            .any(|r| r.label == "Für nächsten Stream verwenden"));
        ui.library.settings.global.app_locale = "en-US".into();

        // Accept "Use for next stream" via A.
        ui.input(A).unwrap();
        assert!(ui.connection_test.is_none());
        assert!(ui.next_stream_bitrate.is_some());
        assert!(ui.message.contains("20.0 Mbps"));
        // Saved settings on disk remain untouched.
        let settings_after = artemis_settings::Settings::load(ui.library.home()).unwrap();
        assert_eq!(
            settings_before.stream.bitrate_kbps,
            settings_after.stream.bitrate_kbps
        );

        // Input-only launch must NOT consume or apply the override.
        let app = live.apps[0].clone();
        ui.dispatch(Effect::Launch(artemis_host_ui::LaunchAction {
            host: 0,
            app: app.clone(),
            resume: false,
            input_only: true,
        }))
        .unwrap();
        match ui.take_action() {
            Some(Action::Launch {
                profile,
                input_only,
                ..
            }) => {
                assert!(input_only);
                assert_eq!(profile.bitrate_kbps, 40_000);
            }
            _ => panic!("expected input-only launch"),
        }
        assert!(ui.next_stream_bitrate.is_some());

        // First regular launch consumes and applies the 20 Mbps override.
        ui.dispatch(Effect::Launch(artemis_host_ui::LaunchAction {
            host: 0,
            app: app.clone(),
            resume: false,
            input_only: false,
        }))
        .unwrap();
        match ui.take_action() {
            Some(Action::Launch {
                profile,
                input_only,
                ..
            }) => {
                assert!(!input_only);
                assert_eq!(profile.bitrate_kbps, 20_000);
            }
            _ => panic!("expected regular launch"),
        }
        assert!(ui.next_stream_bitrate.is_none());

        // Second regular launch reverts to the saved 40 Mbps bitrate.
        ui.dispatch(Effect::Launch(artemis_host_ui::LaunchAction {
            host: 0,
            app: app.clone(),
            resume: false,
            input_only: false,
        }))
        .unwrap();
        match ui.take_action() {
            Some(Action::Launch { profile, .. }) => assert_eq!(profile.bitrate_kbps, 40_000),
            _ => panic!("expected second launch"),
        }

        // 4. Failed refresh drops the session AND clears any staged override so a later favorite launch cannot inherit it.
        ui.apply(Reply::ConnectionTest(make_outcome(
            BandwidthOutcome::Measured {
                mbps: 25.0,
                bytes: 4 * 1024 * 1024,
                elapsed_ms: 1342,
                short_sample: false,
            },
            recommend_bitrate(40_000, 25.0),
        )))
        .unwrap();
        ui.input(A).unwrap();
        assert!(ui.next_stream_bitrate.is_some());
        ui.start("Loading applications...", |_| Err("Refresh failed".into()))
            .unwrap();
        ui.pending.as_mut().unwrap().reload = Reload::Manual;
        wait(&mut ui);
        assert!(ui.apps.is_none());
        assert!(ui.next_stream_bitrate.is_none());
        // Reconnecting via a later launch uses the original 40 Mbps profile.
        connect(&mut ui);
        ui.dispatch(Effect::Launch(artemis_host_ui::LaunchAction {
            host: 0,
            app: app.clone(),
            resume: false,
            input_only: false,
        }))
        .unwrap();
        match ui.take_action() {
            Some(Action::Launch { profile, .. }) => assert_eq!(profile.bitrate_kbps, 40_000),
            _ => panic!("expected launch after reconnect"),
        }

        // 5. Disconnect and network change clear any staged override.
        ui.apply(Reply::ConnectionTest(make_outcome(
            BandwidthOutcome::Measured {
                mbps: 25.0,
                bytes: 4 * 1024 * 1024,
                elapsed_ms: 1342,
                short_sample: false,
            },
            recommend_bitrate(40_000, 25.0),
        )))
        .unwrap();
        ui.input(A).unwrap();
        assert!(ui.next_stream_bitrate.is_some());
        ui.dispatch(Effect::Disconnect).unwrap();
        assert!(ui.next_stream_bitrate.is_none());

        connect(&mut ui);
        ui.apply(Reply::ConnectionTest(make_outcome(
            BandwidthOutcome::Measured {
                mbps: 25.0,
                bytes: 4 * 1024 * 1024,
                elapsed_ms: 1342,
                short_sample: false,
            },
            recommend_bitrate(40_000, 25.0),
        )))
        .unwrap();
        ui.input(A).unwrap();
        assert!(ui.next_stream_bitrate.is_some());
        ui.network([10, 0, 0, 9], [255, 255, 255, 0]);
        assert!(ui.next_stream_bitrate.is_none());
    }
}
