//! Controller-driven host and app browser. No networking, file writes or launch
//! operations happen here. Pause input while an effect is pending, and supply
//! fresh model data on completion. Only pass authenticated host responses.
#![forbid(unsafe_code)]
mod graphics;
mod tabs;
mod view;
mod web;
use artemis_discovery::{
    ordered_candidates,
    wol::{WakeOnLanOverride, WakeOnLanOverridesStore},
    DiscoveryCandidate,
};
use artemis_host::{App, ServerInfo};
use artemis_library::{app_page, trim_app_search, Favorite, Host, HostLibrary, PAGE_SIZE};
use artemis_settings::ProfileStore;
pub use web::{console_url, Run, WebConfig};

/// HidNpadButton masks from libnx services/hid.h. Use newly pressed buttons.
pub mod keys {
    pub const A: u64 = 1;
    pub const B: u64 = 2;
    pub const X: u64 = 4;
    pub const Y: u64 = 8;
    pub const STICK_R: u64 = 1 << 5;
    pub const L: u64 = 1 << 6;
    pub const R: u64 = 1 << 7;
    pub const ZL: u64 = 1 << 8;
    pub const ZR: u64 = 1 << 9;
    pub const PLUS: u64 = 1 << 10;
    pub const MINUS: u64 = 1 << 11;
    pub const LEFT: u64 = 1 << 12;
    pub const UP: u64 = 1 << 13;
    pub const RIGHT: u64 = 1 << 14;
    pub const DOWN: u64 = 1 << 15;
}

#[derive(Clone, Copy)]
pub struct Connected<'a> {
    pub info: &'a ServerInfo,
    pub identity: Option<&'a artemis_host::HostIdentity>,
    pub apps: &'a [App],
    /// Actual GameStream endpoint used, including any port.
    pub address: &'a str,
}

impl<'a> Connected<'a> {
    fn running(self, app: &App) -> bool {
        app.id > 0
            && self.info.current_game == app.id
            && (app.uuid.is_empty()
                || self.info.current_game_uuid.is_empty()
                || app.uuid == self.info.current_game_uuid)
    }

    // Check the full list, including entries hidden by search or title deduplication.
    fn unique_app(self, id: i32) -> Option<&'a App> {
        App::unique(self.apps, id)
    }

    fn revalidate(self, selected: &mut App) -> bool {
        let Some(fresh) = selected.resolve_in(self.apps) else {
            return false;
        };
        // Apollo command positions may change without changing app identity.
        selected.server_order = fresh.server_order;
        true
    }
}

#[derive(Clone, Copy)]
pub struct Model<'a> {
    pub hosts: &'a HostLibrary,
    pub profiles: &'a ProfileStore,
    pub apps: Option<Connected<'a>>,
    pub wol: Option<&'a WakeOnLanOverridesStore>,
    pub show_web_config: bool,
}

impl<'a> Model<'a> {
    /// Only the paired application snapshot can supply a missing host MAC.
    /// A usable saved MAC always wins, including its original spelling.
    /// Keep address-only selections made offline if the learned MAC has no
    /// binding. An unbound host also remains editable from its saved address.
    pub fn profile_key(self, host: &'a Host) -> &'a str {
        let saved = host.profile_key("");
        let Some(session) = self.apps.filter(|s| s.info.paired) else {
            return saved;
        };
        let connected = host.profile_key(&session.info.mac);
        if connected != saved && self.profiles.selected_for_host(connected).is_some() {
            connected
        } else {
            saved
        }
    }

    pub fn selected_profile(self, host: &'a Host) -> Option<&'a artemis_settings::Profile> {
        self.profiles.selected_for_host(self.profile_key(host))
    }
}

/// Read-only serverinfo check. Only Ready carries an authenticated address.
#[derive(Debug, PartialEq, Eq)]
pub enum HostStatus {
    Offline,
    PairRequired,
    Unverified,
    Ready(String),
}
impl HostStatus {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Offline => "Host offline",
            Self::PairRequired => "Pairing required",
            Self::Unverified => "Could not verify host",
            Self::Ready(_) => "Ready",
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum ProfileAction {
    Pick,
    Manage,
    New,
    Edit,
    Rename,
    Delete,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdentitySource {
    Artemis,
    Moonlight,
    AriaNxRust,
    ArtemisNx,
}

impl IdentitySource {
    pub const ALL: [Self; 4] = [
        Self::Artemis,
        Self::Moonlight,
        Self::AriaNxRust,
        Self::ArtemisNx,
    ];

    pub fn directory(&self) -> &'static str {
        match self {
            Self::Artemis => "Artemis-Switch",
            Self::Moonlight => "Moonlight-Switch",
            Self::AriaNxRust => "AriaNX-Rust",
            Self::ArtemisNx => "Artemis-NX",
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct LaunchAction {
    pub host: usize,
    pub app: App,
    pub resume: bool,
    pub input_only: bool,
}

/// A routed network from the active VPN directory, not a directly dialable peer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Subnet {
    pub cidr: String,
    pub input_prefix: String,
    pub via: String,
    pub peer_id: String,
}

/// Process at most one returned effect per button sample. SaveCandidate needs a
/// verified lookup over its original route. Pair must retain the previous pin
/// until a new PIN exchange succeeds. Refresh after a successful Quit.
#[derive(Debug, PartialEq, Eq)]
pub enum Effect {
    Endpoint(usize, usize, EndpointAction),
    Benchmarks,
    About,
    Exit,
    Settings,
    SettingsTab(usize),
    AriaLink,
    /// A passive status refresh for a user-selected sidebar host.
    InspectHost(usize),
    AddHost,
    AddSubnet(Subnet),
    Discover,
    SaveCandidate(DiscoveryCandidate),
    Connect(usize),
    Pair(usize),
    RetryForgotten(String),
    VerifyRoute {
        host: usize,
        endpoint: usize,
        address: String,
        provider: String,
        pair: bool,
    },
    /// Local copy only. Connecting and entering a PIN are separate actions.
    ImportSettings(IdentitySource),
    ImportIdentity {
        host: usize,
        source: IdentitySource,
    },
    Wake(usize),
    WakeMac(usize),
    CombinationTest(usize),
    ConnectionTest(usize),
    CheckHost(usize),
    MoveHost {
        from: usize,
        to: usize,
    },
    RenameHost(usize),
    DeleteHost(usize),
    Disconnect,
    Refresh(usize),
    Search,
    ShowWebConfig(String),
    Favorite {
        host: usize,
        app: App,
        on: bool,
    },
    Profile {
        host: usize,
        action: ProfileAction,
    },
    OpenFavorite {
        host: usize,
        app: App,
    },
    Launch(LaunchAction),
    Quit {
        host: usize,
        app_id: i32,
    },
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub enum Page {
    #[default]
    Hosts,
    Favorites,
    HostOptions,
    ImportSettings,
    Discovery,
    Applications,
    HostSettings,
}

/// Aria Link saves a `usb-<id>.invalid` name that only works while USB is
/// connected. Show what it is instead.
pub fn address_name(address: &str) -> &str {
    if artemis_discovery::usb_hint(address) {
        // Labels keep ASCII only.
        "Aria Link (USB)"
    } else {
        address
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndpointAction {
    Add,
    Edit,
    Label,
    Test,
    Up,
    Down,
    Remove,
}

#[derive(Debug, Clone, Copy)]
enum Row<'a> {
    Host(usize),
    Favorite(usize, &'a Favorite),
    Manual,
    Discover,
    Import,
    Candidate(usize),
    Subnet(usize),
    Connect,
    Addresses,
    Address(usize),
    Endpoint(EndpointAction, &'static str),
    #[cfg(feature = "switch-private-tests")]
    CombinationTest,
    CheckHost,
    Pair,
    ImportSettings(IdentitySource),
    ImportIdentity(IdentitySource),
    /// Opens the list of sources above.
    Identities,
    Wake,
    WakeMac,
    MoveHostUp(Option<usize>),
    MoveHostDown(Option<usize>),
    Rename,
    Delete,
    Profile,
    ConnectionTest,
    App(&'a App),
    More(usize),
    Web,
    Disconnect,
}

struct Prompt {
    label: String,
    identity: String,
    favorite_host: Option<Box<Host>>,
    // Quit carries only an ID to the backend. Keep the actual presented
    // identity here until the user accepts or dismisses the prompt.
    quit_app: Option<App>,
    game_uuid: Option<String>,
    profile: Option<String>,
    effect: Effect,
}

#[derive(Clone, Copy, PartialEq)]
enum Scan {
    Idle,
    Requested,
    Searching,
    Empty,
}

pub struct Browser {
    page: Page,
    host: usize,
    row: usize,
    focus: Option<App>,
    sidebar_focus: Option<usize>,
    sidebar_bottom: Option<usize>,
    main_tabs: Option<tabs::MainTabs>,
    benchmarks: bool,
    switch_picker: bool,
    filter: String,
    limit: usize,
    candidates: Vec<DiscoveryCandidate>,
    subnets: Vec<Subnet>,
    scan: Scan,
    addresses: bool,
    identities: bool,
    selected_address: Option<usize>,
    status: Option<HostStatus>,
    /// No certificate is saved, so there is nothing to pair "again".
    unpaired: bool,
    prompt: Option<Prompt>,
    web: Option<WebConfig>,
    notice: &'static str,
}

impl Default for Browser {
    fn default() -> Self {
        Self {
            page: Page::Hosts,
            host: 0,
            row: 0,
            focus: None,
            sidebar_focus: None,
            sidebar_bottom: None,
            main_tabs: None,
            benchmarks: false,
            switch_picker: false,
            filter: String::new(),
            limit: PAGE_SIZE,
            candidates: vec![],
            scan: Scan::Idle,
            subnets: vec![],
            addresses: false,
            identities: false,
            selected_address: None,
            status: None,
            unpaired: false,
            prompt: None,
            web: None,
            notice: "",
        }
    }
}

impl Browser {
    pub fn page(&self) -> Page {
        self.page
    }
    pub fn host_index(&self) -> usize {
        self.host
    }
    pub fn clear_status(&mut self) {
        self.status = None;
    }

    /// Connect already pairs a PC that has no saved certificate.
    pub fn set_unpaired(&mut self, unpaired: bool) {
        self.unpaired = unpaired;
    }

    pub fn checked(&mut self, model: Model<'_>, index: usize, status: HostStatus) {
        if index != self.host {
            return;
        }
        let Some(host) = model.hosts.list().get(index) else {
            return;
        };
        let has_lan = host
            .endpoints
            .iter()
            .any(|e| !e.extra.contains_key("provider_id") && !e.extra.contains_key("peer_id"));
        // Focus Wake only after a failed reachability check. A failed
        // certificate or revoked pairing must never suggest waking the host.
        if self.page == Page::HostOptions && !self.submenu() {
            self.row = if status == HostStatus::Offline && has_lan && self.can_wake(model) {
                self.rows(model)
                    .iter()
                    .position(|row| matches!(row, Row::Wake))
                    .unwrap_or(0)
            } else {
                0
            };
        }

        self.status = Some(status);
    }

    fn usb_address(&self, model: Model<'_>, index: usize) -> bool {
        model.hosts.list().get(self.host).is_some_and(|host| {
            let mut ordered = host.endpoints.iter().collect::<Vec<_>>();
            ordered.sort_by_key(|e| e.priority);
            ordered
                .get(index)
                .is_some_and(|e| artemis_discovery::usb_hint(&e.address))
        })
    }

    fn address_label(&self, model: Model<'_>, index: usize) -> String {
        let Some(host) = model.hosts.list().get(self.host) else {
            return String::new();
        };
        let mut ordered = host.endpoints.iter().collect::<Vec<_>>();
        ordered.sort_by_key(|e| e.priority);
        let Some(endpoint) = ordered.get(index) else {
            return String::new();
        };
        let address = endpoint.address.as_str();
        // Compare the real address, but never show the internal USB name.
        let marker = if matches!(&self.status, Some(HostStatus::Ready(a)) if a==address) {
            "Verified · "
        } else if index == 0 {
            "Preferred · "
        } else {
            ""
        };
        // One PC can hold an outdated USB entry after its port or ID changes.
        // Tell them apart by the end of the ID and the port.
        let usb = |e: &&artemis_library::HostEndpoint| artemis_discovery::usb_hint(&e.address);
        let mut name = address_name(address).to_owned();
        if usb(endpoint) && ordered.iter().filter(|e| usb(e)).count() > 1 {
            if let Some((id, port)) = address.split_once(".invalid") {
                name.push_str(&format!(" {}{port}", &id[id.len() - 4..]));
            }
        }
        let address = view::label(&name, 256);
        if endpoint.label.trim().is_empty() {
            format!("{marker}{address}")
        } else {
            format!("{marker}{}  ·  {address}", view::label(&endpoint.label, 24))
        }
    }

    fn connect_label(&self) -> String {
        match &self.status {
            Some(status) => format!("Connect  ·  {}", status.label()),
            None => "Connect".into(),
        }
    }

    fn status_address<'a>(&'a self, host: &'a Host) -> &'a str {
        let address = match &self.status {
            Some(HostStatus::Ready(address)) => address.as_str(),
            _ => host.preferred_address(),
        };
        address_name(address)
    }

    pub fn web_config(&self) -> Option<&WebConfig> {
        self.web.as_ref()
    }

    fn web_url(&self, model: Model<'_>) -> Option<String> {
        let session = model.apps?;
        let host = model.hosts.list().get(self.host);
        let address = if session.address.is_empty() {
            host?.preferred_address()
        } else {
            session.address
        };
        // A browser cannot open the internal USB name. Use a network address.
        let address = if artemis_discovery::usb_hint(address) {
            let mut ordered = host?.endpoints.iter().collect::<Vec<_>>();
            ordered.sort_by_key(|e| e.priority);
            let network = ordered
                .into_iter()
                .find(|e| !artemis_discovery::usb_hint(&e.address))?;
            network.address.as_str()
        } else {
            address
        };
        let kind = session.identity.map_or(session.info.kind, |i| i.kind);
        console_url(address, kind)
    }

    pub fn query(&self) -> &str {
        &self.filter
    }

    /// A confirmation belongs to the input and host state that opened it.
    pub fn interrupt(&mut self) {
        self.prompt = None;
        self.web = None;
        self.clear_status();
    }

    /// Call after storing a host, or after deleting one with the new selection.
    pub fn saved(&mut self, host: usize) {
        *self = Self {
            host,
            ..Self::default()
        };
    }
    /// Call after saving a removal. favorite_tab.cpp clamps the local cell
    /// index within its host section before moving to another host.
    pub fn favorite_removed(&mut self, model: Model<'_>) {
        if self.page != Page::Favorites {
            return;
        }
        let rows = self.rows(model);
        self.row = self.cursor(&rows);
        if let Some(last) = rows
            .iter()
            .rposition(|row| matches!(row, Row::Favorite(host, _) if *host == self.host))
        {
            self.row = self.row.min(last);
        }
        if let Some(Row::Favorite(host, _)) = rows.get(self.row) {
            self.host = *host;
        }
    }

    /// Publish a new authenticated connection. For refresh, simply replace the
    /// connected model without calling connected() to retain search and focus.
    pub fn connected(&mut self, host: usize) {
        self.saved(host);
        self.page = Page::Applications;
        self.row = 1;
    }
    pub fn discovered(&mut self, candidates: Vec<DiscoveryCandidate>) {
        self.discovered_with_subnets(candidates, Vec::new())
    }
    pub fn discovered_with_subnets(
        &mut self,
        candidates: Vec<DiscoveryCandidate>,
        subnets: Vec<Subnet>,
    ) {
        self.saved(self.host);
        self.page = Page::Discovery;
        self.update_discovery(candidates, subnets);
    }

    /// Entering Add Host requests one automatic search. A redraw never does.
    pub fn begin_auto_scan(&mut self) -> bool {
        if self.scan != Scan::Requested {
            return false;
        }
        self.scan = Scan::Searching;
        true
    }

    pub fn end_auto_scan(&mut self) {
        self.scan = Scan::Idle;
    }

    /// An automatic scan appends rows without moving focus or closing dialogs.
    pub fn update_discovery(&mut self, candidates: Vec<DiscoveryCandidate>, subnets: Vec<Subnet>) {
        if self.page != Page::Discovery {
            return;
        }
        self.candidates = ordered_candidates(candidates);
        self.subnets = subnets;
        self.scan = if self.candidates.is_empty() && self.subnets.is_empty() {
            Scan::Empty
        } else {
            Scan::Idle
        };
    }
    pub fn search(&mut self, query: &str) {
        if self.page != Page::Applications || self.prompt.is_some() {
            return;
        }
        self.filter = trim_app_search(query)
            .chars()
            .filter(|c| !c.is_control())
            .take(128)
            .collect();
        self.row = 1;
        self.focus = None;
        self.limit = PAGE_SIZE;
    }

    /// What each row does, for clients that draw icons. Labels are translated,
    /// so they cannot identify a row. Applications have an empty kind.
    pub fn row_kinds(&self, model: Model<'_>) -> Vec<&'static str> {
        self.rows(model)
            .iter()
            .map(|row| match row {
                Row::Host(_) | Row::Candidate(_) => "pc",
                Row::Favorite(..) | Row::App(_) => "",
                Row::Manual => "pc",
                Row::Discover | Row::Subnet(_) => "scan",
                Row::Import | Row::ImportSettings(_) => "import",
                Row::Connect => "connect",
                Row::Addresses | Row::Address(_) => "addresses",
                Row::Endpoint(action, _) => match action {
                    EndpointAction::Add => "add",
                    EndpointAction::Edit | EndpointAction::Label => "rename",
                    EndpointAction::Test => "check",
                    EndpointAction::Up => "up",
                    EndpointAction::Down => "down",
                    EndpointAction::Remove => "delete",
                },
                #[cfg(feature = "switch-private-tests")]
                Row::CombinationTest => "check",
                Row::CheckHost | Row::ConnectionTest => "check",
                Row::Pair => "pair",
                Row::ImportIdentity(_) | Row::Identities => "identity",
                Row::Wake | Row::WakeMac => "wake",
                Row::MoveHostUp(_) => "up",
                Row::MoveHostDown(_) => "down",
                Row::Rename => "rename",
                Row::Delete => "delete",
                Row::Profile => "profile",
                Row::More(_) => "load",
                Row::Web => "web",
                Row::Disconnect => "disconnect",
            })
            .collect()
    }

    fn rows<'a>(&self, model: Model<'a>) -> Vec<Row<'a>> {
        match self.page {
            Page::Hosts => (0..model.hosts.list().len()).map(Row::Host).collect(),
            Page::Favorites => model
                .hosts
                .list()
                .iter()
                .enumerate()
                .flat_map(|(index, h)| h.favorites.iter().map(move |f| Row::Favorite(index, f)))
                .collect(),
            Page::Discovery => [Row::Manual, Row::Discover, Row::Import]
                .into_iter()
                .take(self.add_controls())
                .chain((0..self.candidates.len()).map(Row::Candidate))
                .chain((0..self.subnets.len()).map(Row::Subnet))
                .collect(),
            Page::ImportSettings => IdentitySource::ALL
                .into_iter()
                .map(Row::ImportSettings)
                .collect(),
            Page::HostOptions => {
                if self.addresses {
                    use EndpointAction::*;
                    let n = model
                        .hosts
                        .list()
                        .get(self.host)
                        .map_or(0, |h| h.endpoints.len());
                    if let Some(i) = self.selected_address.filter(|i| *i < n) {
                        let mut actions = vec![Row::Endpoint(Test, "Test address")];
                        // Aria Link writes this address itself and finds the PC by it.
                        if !self.usb_address(model, i) {
                            actions.push(Row::Endpoint(Edit, "Edit address"));
                        }
                        actions.push(Row::Endpoint(Label, "Label (optional)"));
                        if i > 0 {
                            actions.push(Row::Endpoint(Up, "Move up"));
                        }
                        if i + 1 < n {
                            actions.push(Row::Endpoint(Down, "Move down"));
                        }
                        if n > 1 {
                            actions.push(Row::Endpoint(Remove, "Remove address"));
                        }
                        return actions;
                    }
                    return (0..n)
                        .map(Row::Address)
                        .chain([Row::Endpoint(Add, "Add address"), Row::WakeMac])
                        .collect();
                }
                if self.identities {
                    return IdentitySource::ALL
                        .into_iter()
                        .map(Row::ImportIdentity)
                        .collect();
                }
                let mut rows = vec![
                    Row::Connect,
                    Row::Addresses,
                    Row::Wake,
                    Row::Pair,
                    // The profile list ends with "Manage profiles".
                    Row::Profile,
                ];
                let count = model.hosts.list().len();
                if self.main_tabs.is_some() && count > 1 {
                    // Keep both targets stationary for repeated taps, including at an edge.
                    rows.push(Row::MoveHostUp(self.host.checked_sub(1)));
                    rows.push(Row::MoveHostDown(
                        (self.host + 1 < count).then_some(self.host + 1),
                    ));
                }
                rows.extend([Row::Rename, Row::Delete]);
                if self.unpaired && !matches!(self.status, Some(HostStatus::Ready(_))) {
                    rows.retain(|row| !matches!(row, Row::Pair));
                }
                // Importing a key only helps before the first pairing.
                if !matches!(self.status, Some(HostStatus::Ready(_))) {
                    rows.push(Row::Identities);
                }
                // The root sidebar replaces the host shortcuts. Keep an
                // explicit check reachable on touch, including VPN hosts
                // that deliberately skip passive checks on selection.
                if self.main_tabs.is_some() {
                    rows.push(Row::CheckHost);
                    #[cfg(feature = "switch-private-tests")]
                    if cfg!(target_os = "horizon") {
                        rows.push(Row::CombinationTest);
                    }
                }

                rows
            }
            Page::HostSettings => {
                let mut rows = vec![Row::Profile, Row::ConnectionTest, Row::Disconnect];
                if model.show_web_config {
                    rows.insert(0, Row::Web);
                }
                rows
            }
            Page::Applications => {
                let Some(host) = model.hosts.list().get(self.host) else {
                    return vec![];
                };
                let Some(session) = model.apps else {
                    return vec![];
                };
                let info = session.info;
                let page = app_page(
                    session.apps,
                    host,
                    info.current_game,
                    info.kind.apollo_family(),
                    &self.filter,
                    self.limit,
                );
                let mut rows = vec![Row::Profile];
                rows.extend(page.visible.iter().copied().map(Row::App));
                if page.has_more() {
                    rows.push(Row::More(page.next_limit));
                }
                rows
            }
        }
    }

    fn cursor(&self, rows: &[Row<'_>]) -> usize {
        if let Some(focus) = &self.focus {
            // Preserve the tile across reordering, even when IDs are reused.
            if let Some(index) = rows.iter().position(|row| {
                matches!(row, Row::App(app) if app.id == focus.id && app.name == focus.name && app.uuid == focus.uuid)
            }) {
                return index;
            }
        }
        let current = if self.page == Page::Hosts {
            self.host
        } else {
            self.row
        };
        current.min(rows.len().saturating_sub(1))
    }

    /// A list opened from the host's options, closed again with B.
    fn submenu(&self) -> bool {
        self.addresses || self.identities
    }

    fn go(&mut self, page: Page) {
        self.identities = false;
        self.addresses = false;
        self.selected_address = None;
        if self.page != page {
            self.scan = if page == Page::Discovery {
                Scan::Requested
            } else {
                Scan::Idle
            };
        }
        // A hidden discovery result can outlive its LAN or VPN route.
        if self.page == Page::Discovery && page != Page::Discovery {
            self.candidates.clear();
            self.subnets.clear();
        }
        self.page = page;
        if !matches!(page, Page::HostOptions | Page::Discovery | Page::Favorites) {
            self.main_tabs = None;
        }
        self.row = usize::from(page == Page::Applications);
        self.focus = None;
    }

    fn prompt(&mut self, model: Model<'_>, label: String, effect: Effect) -> Option<Effect> {
        self.queue_prompt(model, label, effect, None)
    }

    fn queue_prompt(
        &mut self,
        model: Model<'_>,
        label: String,
        effect: Effect,
        quit_app: Option<App>,
    ) -> Option<Effect> {
        let host = model.hosts.list().get(self.host)?;
        self.prompt = Some(Prompt {
            label,
            identity: host.credential_id(),
            // The route can change without rotating the saved credential.
            favorite_host: (self.page == Page::Favorites || self.addresses)
                .then(|| Box::new(host.clone())),
            quit_app,
            game_uuid: model.apps.map(|s| s.info.current_game_uuid.clone()),
            profile: model.selected_profile(host).map(|p| p.id.clone()),
            effect,
        });
        None
    }

    /// Recovery is attached to the staged address, never a selected list row.
    pub fn review_forgotten(&mut self, address: &str) -> bool {
        if !matches!(self.page, Page::Hosts | Page::Discovery)
            || self.prompt.is_some()
            || address.is_empty()
        {
            return false;
        }
        self.prompt = Some(Prompt {
            label: format!(
                "Replace saved certificate for {}? Verify the PIN.",
                view::label(address, 28)
            ),
            identity: String::new(),
            favorite_host: None,
            quit_app: None,
            game_uuid: None,
            profile: None,
            effect: Effect::RetryForgotten(address.to_owned()),
        });
        true
    }

    pub fn network_confirmation(&self) -> bool {
        matches!(
            self.prompt.as_ref().map(|p| &p.effect),
            Some(
                Effect::Pair(_)
                    | Effect::RetryForgotten(_)
                    | Effect::VerifyRoute { .. }
                    | Effect::OpenFavorite { .. }
                    | Effect::Launch(_)
                    | Effect::Quit { .. }
            )
        )
    }

    pub fn reviewing_forgotten(&self) -> bool {
        matches!(
            self.prompt.as_ref().map(|p| &p.effect),
            Some(Effect::RetryForgotten(_))
        )
    }

    /// The host worker has only inspected the route table. This confirmation
    /// is required before opening a tunnel or starting a pairing exchange.
    pub fn review_route(
        &mut self,
        model: Model<'_>,
        endpoint: usize,
        provider: &str,
        pair: bool,
    ) -> bool {
        if !matches!(self.page, Page::HostOptions | Page::Hosts) || self.prompt.is_some() {
            return false;
        }
        let Some(route) = model
            .hosts
            .list()
            .get(self.host)
            .and_then(|host| host.endpoints.get(endpoint))
        else {
            return false;
        };
        let address = route.address.trim().to_owned();
        let action = if pair {
            "Pair by PIN"
        } else {
            "Check saved certificate"
        };
        self.prompt(
            model,
            format!("VPN peer changed. {action} and save {provider} for {address}?"),
            Effect::VerifyRoute {
                host: self.host,
                endpoint,
                provider: provider.to_owned(),
                address,
                pair,
            },
        );
        true
    }

    fn confirm(&mut self, model: Model<'_>) -> Option<Effect> {
        let mut p = self.prompt.take()?;
        if matches!(p.effect, Effect::ImportSettings(_)) {
            return (self.page == Page::ImportSettings
                && model.hosts.list().is_empty()
                && model.apps.is_none())
            .then_some(p.effect);
        }
        if matches!(p.effect, Effect::RetryForgotten(_)) {
            return (matches!(self.page, Page::Hosts | Page::Discovery) && model.apps.is_none())
                .then_some(p.effect);
        }
        // Leaving stays valid whatever the running app did meanwhile.
        if p.effect == Effect::Disconnect {
            self.saved(self.host);
            return Some(p.effect);
        }
        let host = model.hosts.list().get(self.host)?;
        let info = model.apps.map(|s| s.info);
        let profile = model.selected_profile(host).map(|p| p.id.as_str());
        let valid = host.credential_id() == p.identity
            && p.favorite_host.as_deref().is_none_or(|saved| saved == host)
            && profile == p.profile.as_deref()
            && p.game_uuid.as_deref() == info.map(|s| s.current_game_uuid.as_str())
            && match &mut p.effect {
                Effect::VerifyRoute {
                    endpoint, address, ..
                } => host
                    .endpoints
                    .get(*endpoint)
                    .is_some_and(|e| e.address.trim() == address),
                Effect::Quit { app_id, .. } => model.apps.is_some_and(|s| {
                    s.info.current_game == *app_id
                        && p.quit_app
                            .as_mut()
                            .is_some_and(|app| app.id == *app_id && s.revalidate(app))
                }),
                Effect::OpenFavorite { app, .. } if p.favorite_host.is_some() => {
                    let mut matches = host.favorites.iter().filter(|f| f.id == app.id);
                    matches.next().is_some_and(|f| f.selection() == *app)
                        && matches.next().is_none()
                }
                Effect::Launch(action) => model.apps.is_some_and(|s| {
                    let expected = if action.resume { action.app.id } else { 0 };
                    s.info.current_game == expected && s.revalidate(&mut action.app)
                }),
                _ => true,
            };
        if !valid {
            self.notice = "Host, app or profile changed. Please choose again.";
            return None;
        }
        if matches!(p.effect, Effect::DeleteHost(_)) {
            self.go(Page::Hosts);
        }
        Some(p.effect)
    }

    fn quit(&mut self, model: Model<'_>) -> Option<Effect> {
        let session = model.apps?;
        let app_id = session.info.current_game;
        if app_id == 0 {
            self.notice = "No running app.";
            return None;
        }
        let Some(app) = session
            .unique_app(app_id)
            .filter(|app| session.running(app))
        else {
            self.notice = "Invalid application ID.";
            return None;
        };
        let name = view::label(&app.name, 40);
        self.queue_prompt(
            model,
            format!("Quit {name}? Unsaved work may be lost."),
            Effect::Quit {
                host: self.host,
                app_id,
            },
            Some(app.clone()),
        )
    }

    fn profile(&mut self, model: Model<'_>, action: ProfileAction) -> Option<Effect> {
        let host = model.hosts.list().get(self.host)?;
        let selected = model.selected_profile(host);
        let action = match action {
            ProfileAction::Edit if selected.is_none() => ProfileAction::New,
            ProfileAction::Rename | ProfileAction::Delete if selected.is_none() => {
                self.notice = "Select a profile first.";
                return None;
            }
            a => a,
        };
        let effect = Effect::Profile {
            host: self.host,
            action,
        };
        if matches!(
            effect,
            Effect::Profile {
                action: ProfileAction::Delete,
                ..
            }
        ) {
            return self.prompt(
                model,
                format!("Delete profile {}?", view::label(&selected?.name, 52)),
                effect,
            );
        }
        Some(effect)
    }

    fn wake_mac(&self, model: Model<'_>) -> String {
        use artemis_discovery::wol::normalize_mac_address;
        let Some(host) = model.hosts.list().get(self.host) else {
            return String::new();
        };
        let saved = model
            .wol
            .and_then(|store| normalize_mac_address(&store.get(host.profile_key("")).mac));
        let source = if saved.is_some() { "Manual" } else { "Host" };
        let Some(mac) = saved.or_else(|| normalize_mac_address(&host.mac)) else {
            return "Enter LAN MAC".into();
        };
        let display = (0..6)
            .map(|i| &mac[i * 2..i * 2 + 2])
            .collect::<Vec<_>>()
            .join(":");
        format!("{source}  {display}")
    }

    fn can_wake(&self, model: Model<'_>) -> bool {
        let Some(host) = model.hosts.list().get(self.host) else {
            return false;
        };
        let wol: WakeOnLanOverride = model
            .wol
            .map(|store| store.get(host.profile_key("")))
            .unwrap_or_default();
        wol.can_wake(&host.mac)
    }

    fn wake(&mut self, model: Model<'_>) -> Option<Effect> {
        if !self.can_wake(model) {
            self.notice = "Open Addresses and set the Wake-on-LAN MAC.";
            return None;
        }
        Some(Effect::Wake(self.host))
    }
}

impl Browser {
    /// Feed one padGetButtonsDown bitmask. The caller owns busy state and
    /// cancellation while backend effects are outstanding.
    pub fn input(&mut self, keys: u64, model: Model<'_>) -> Option<Effect> {
        self.sidebar_focus = None;
        self.route(keys, model, None)
    }

    fn route(
        &mut self,
        keys: u64,
        model: Model<'_>,
        screen: Option<&mut artemis_display::Page>,
    ) -> Option<Effect> {
        use keys::*;
        if keys & PLUS != 0 {
            return Some(Effect::Exit);
        }
        if keys == 0 {
            return None;
        }
        self.notice = "";
        if self.page == Page::HostOptions && self.host >= model.hosts.list().len() {
            self.saved(0);
            self.notice = "Host no longer available.";
            return None;
        }
        let connected = matches!(self.page, Page::Applications | Page::HostSettings);
        if connected
            && (!model.apps.is_some_and(|s| s.info.paired) || self.host >= model.hosts.list().len())
        {
            self.saved(0);
            self.notice = "Connection closed.";
            return Some(Effect::Disconnect);
        }
        if let Some(web) = &self.web {
            if keys & B != 0 {
                self.web = None;
            } else if keys == A && model.show_web_config {
                // A manual refresh can finish while the applet is open.
                // Reopening must use the exact address displayed to the user.
                if self.web_url(model).as_deref() != Some(web.url.as_str()) {
                    self.web = None;
                    self.notice = "Host, app or profile changed. Please choose again.";
                    return None;
                }
                return Some(Effect::ShowWebConfig(web.url.clone()));
            }
            return None;
        }
        if self.prompt.is_some() {
            if keys & B != 0 {
                self.prompt = None;
            } else if keys == A {
                return self.confirm(model);
            }
            return None;
        }
        if self.identities && keys & B != 0 {
            self.identities = false;
            self.row = self
                .rows(model)
                .iter()
                .position(|row| matches!(row, Row::Identities))
                .unwrap_or(0);
            return None;
        }
        if self.addresses && keys & B != 0 {
            if let Some(i) = self.selected_address.take() {
                self.row = i;
            } else {
                self.addresses = false;
                self.row = 0;
            }
            return None;
        }
        if let Some(screen) = screen {
            return self.navigate(keys, model, screen);
        }
        if keys & B != 0 {
            return match self.page {
                Page::Hosts => Some(Effect::Exit),
                Page::HostSettings => {
                    self.go(Page::Applications);
                    None
                }
                // B is easy to press by reflex, so leaving the PC asks first.
                Page::Applications => {
                    self.prompt(model, "Disconnect from this PC?".into(), Effect::Disconnect)
                }
                _ => {
                    self.saved(self.host);
                    None
                }
            };
        }
        let rows = self.rows(model);
        let current = self.cursor(&rows);
        if keys & (UP | DOWN) != 0 && !rows.is_empty() {
            let next = if keys & UP != 0 {
                (current + rows.len() - 1) % rows.len()
            } else {
                (current + 1) % rows.len()
            };
            if self.page == Page::Hosts {
                self.clear_status();
                self.host = next;
            } else {
                self.row = next;
            }
            self.focus = match rows[next] {
                Row::App(a) => Some(a.clone()),
                _ => None,
            };
            return None;
        }
        if self.page == Page::Hosts {
            self.host = current;
            if keys & ZR != 0 {
                self.go(Page::Favorites);
                return None;
            }
            if keys & ZL != 0 {
                return Some(Effect::About);
            }
            if keys & MINUS != 0 {
                return Some(Effect::Settings);
            }
            if keys & X != 0 {
                return Some(Effect::AddHost);
            }
            if keys & Y != 0 {
                return Some(Effect::Discover);
            }
            if keys & L != 0 {
                return self.wake(model);
            }
            if keys & R != 0 {
                self.go(if rows.is_empty() {
                    Page::ImportSettings
                } else {
                    Page::HostOptions
                });
                return None;
            }
        }
        if self.page == Page::Discovery {
            if keys & Y != 0 {
                return Some(Effect::Discover);
            }
            if keys & X != 0 {
                return Some(Effect::AddHost);
            }
        }
        if connected {
            if keys & (LEFT | L | RIGHT | R) != 0 {
                let next = if self.page == Page::Applications {
                    Page::HostSettings
                } else {
                    Page::Applications
                };
                self.go(next);
                return None;
            }
            if keys & MINUS != 0 {
                return self.quit(model);
            }
        }
        let row = *rows.get(current)?;
        if let Row::Favorite(host, favorite) = row {
            self.host = host;
            let app = favorite.selection();
            if keys & Y != 0 {
                return Some(Effect::Favorite {
                    host,
                    app,
                    on: false,
                });
            }
            if keys & A == 0 {
                return None;
            }
            if app.id <= 0 || app.name.trim().is_empty() {
                self.notice = "Invalid application ID.";
                return None;
            }
            return self.prompt(
                model,
                format!("Launch {}?", view::label(&app.name, 40)),
                Effect::OpenFavorite { host, app },
            );
        }
        if self.page == Page::Applications {
            if keys & Y != 0 {
                return Some(Effect::Refresh(self.host));
            }
            if keys & ZL != 0 {
                return Some(Effect::Search);
            }
            if keys & ZR != 0 {
                return self.profile(model, ProfileAction::Manage);
            }
            if let Row::App(app) = row {
                if keys & (A | X) == 0 {
                    return None;
                }
                if model.apps?.unique_app(app.id).is_none() {
                    self.notice = "Invalid application ID.";
                    return None;
                }
                // The list may refresh while the launch prompt is open.
                self.focus = Some(app.clone());
                if keys & X != 0 {
                    let on = !model.hosts.list()[self.host].is_favorite(app.id);
                    return Some(Effect::Favorite {
                        host: self.host,
                        app: app.clone(),
                        on,
                    });
                }
            }
        } else if !self.submenu() && matches!(self.page, Page::HostSettings | Page::HostOptions) {
            if self.page == Page::HostOptions && keys & ZL != 0 {
                return Some(Effect::CheckHost(self.host));
            }
            if self.switch_picker && keys & (L | R | ZL | ZR | X | Y) != 0 {
                return None;
            }
            // L and R switch tabs once connected, so these move to ZL and ZR.
            let (new, rename) = if self.page == Page::HostSettings {
                (ZR, ZL)
            } else {
                (R, L)
            };
            if keys & new != 0 {
                return self.profile(model, ProfileAction::New);
            }
            if keys & Y != 0 {
                return self.profile(model, ProfileAction::Edit);
            }
            if keys & X != 0 {
                return self.profile(model, ProfileAction::Delete);
            }
            if keys & rename != 0 {
                return self.profile(model, ProfileAction::Rename);
            }
        }
        if keys & A == 0 {
            return None;
        }
        match row {
            Row::Identities => {
                self.identities = true;
                self.row = 0;
                None
            }
            Row::Addresses => {
                self.addresses = true;
                self.row = 0;
                None
            }
            Row::Address(i) => {
                self.selected_address = Some(i);
                self.row = 0;
                None
            }
            Row::Endpoint(action, _) => {
                let i = self.selected_address.take().unwrap_or(0);
                self.row = match action {
                    EndpointAction::Add => current,
                    EndpointAction::Up => i.saturating_sub(1),
                    EndpointAction::Down => i + 1,
                    _ => i,
                };
                let effect = Effect::Endpoint(self.host, i, action);
                if action == EndpointAction::Remove {
                    return self.queue_prompt(
                        model,
                        format!("Remove {}?", self.address_label(model, i)),
                        effect,
                        None,
                    );
                }
                Some(effect)
            }
            Row::Manual => Some(Effect::AddHost),
            Row::Discover => Some(Effect::Discover),
            Row::Import => {
                if model.hosts.list().is_empty() {
                    self.go(Page::ImportSettings);
                }
                None
            }
            Row::Host(i) => Some(Effect::Connect(i)),
            Row::Favorite(_, _) => None,
            Row::Candidate(i) => Some(Effect::SaveCandidate(self.candidates.get(i)?.clone())),
            Row::Subnet(i) => Some(Effect::AddSubnet(self.subnets.get(i)?.clone())),
            Row::Connect => Some(Effect::Connect(self.host)),
            #[cfg(feature = "switch-private-tests")]
            Row::CombinationTest => Some(Effect::CombinationTest(self.host)),
            Row::CheckHost => Some(Effect::CheckHost(self.host)),
            Row::Pair => self.prompt(
                model,
                "Pair again with this host? Verify the PIN on the host.".into(),
                Effect::Pair(self.host),
            ),
            Row::ImportSettings(source) => {
                if model.hosts.list().is_empty() && model.apps.is_none() {
                    self.prompt = Some(Prompt {
                        label: format!(
                            "Import settings from {}? No keys copied. PIN required.",
                            source.directory()
                        ),
                        identity: String::new(),
                        favorite_host: None,
                        quit_app: None,
                        game_uuid: None,
                        profile: None,
                        effect: Effect::ImportSettings(source),
                    });
                }
                None
            }
            Row::ImportIdentity(source) => self.prompt(
                model,
                format!(
                    "Copy the {} private key for this host? PIN still required.",
                    source.directory()
                ),
                Effect::ImportIdentity {
                    host: self.host,
                    source,
                },
            ),
            Row::Wake => self.wake(model),
            Row::WakeMac => Some(Effect::WakeMac(self.host)),
            Row::MoveHostUp(to) | Row::MoveHostDown(to) => Some(Effect::MoveHost {
                from: self.host,
                to: to?,
            }),
            Row::Rename => Some(Effect::RenameHost(self.host)),
            Row::Delete => self.prompt(
                model,
                "Delete this saved host and its favorites?".into(),
                Effect::DeleteHost(self.host),
            ),
            Row::Profile => self.profile(model, ProfileAction::Pick),
            Row::ConnectionTest => Some(Effect::ConnectionTest(self.host)),
            Row::Disconnect => {
                self.saved(self.host);
                Some(Effect::Disconnect)
            }
            Row::Web => {
                let Some(url) = self.web_url(model) else {
                    let usb_only = model.hosts.list().get(self.host).is_some_and(|h| {
                        !h.endpoints.is_empty()
                            && h.endpoints
                                .iter()
                                .all(|e| artemis_discovery::usb_hint(&e.address))
                    });
                    self.notice = if usb_only {
                        "Add the PC's network address to open its web page."
                    } else {
                        "Invalid web configuration address."
                    };
                    return None;
                };
                // Set the dialog first. An unavailable browser must never hide the QR.
                self.web = Some(WebConfig::new(url.clone()));
                Some(Effect::ShowWebConfig(url))
            }
            Row::More(limit) => {
                self.row = current;
                self.limit = limit;
                None
            }
            Row::App(app) => {
                let current_game = model.apps?.info.current_game;
                if current_game != 0 && current_game != app.id {
                    self.notice = "Another app is running. Press - to quit it first.";
                    return None;
                }
                let resume = current_game == app.id;
                let verb = if resume { "Resume" } else { "Launch" };
                let input_only = app.uuid == "8CB5C136-DA67-4F99-B4A1-F9CD35005CF4";
                self.prompt(
                    model,
                    format!("{verb} {}?", view::label(&app.name, 58)),
                    Effect::Launch(LaunchAction {
                        host: self.host,
                        app: app.clone(),
                        resume,
                        input_only,
                    }),
                )
            }
        }
    }
}
