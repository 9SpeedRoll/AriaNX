//! Graphical front end. Always build a fresh page after a model mutation and
//! reset active Touch gestures on page replacement. Do not forward activations
//! while network work or an applet is pending.
use super::tabs::Tab;
use super::{keys::*, App, Browser, Effect, Model, Page, Row};
use artemis_display::{Action, Confirmation, Page as Screen, Row as Item};

/// Keep the user's script. Filter terminal controls and directional overrides
/// from host strings before embedding them in a command or a confirmation.
fn label(value: &str, width: usize) -> String {
    value
        .chars()
        .filter(|c| {
            !c.is_control() && !matches!(c, '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
        .take(width)
        .collect()
}

// The first entries are page tabs. Remaining sidebar items make controller
// shortcuts reachable from touch, including on an empty host list.
fn sidebar(page: Page) -> &'static [(&'static str, u64)] {
    match page {
        Page::Hosts => &[
            ("Saved hosts", 0),
            ("Add host", X),
            ("Discover", Y),
            ("Host options", R),
            ("Wake on LAN", L),
            ("Settings", MINUS),
            ("About", ZL),
            ("Favorites", ZR),
        ],
        Page::ImportSettings => &[("Import settings", 0), ("Saved hosts", B)],
        Page::Favorites => &[("Favorites", 0), ("Saved hosts", B), ("Unstar", Y)],
        Page::Discovery => &[
            ("Discovered hosts", 0),
            ("Scan again", Y),
            ("Saved hosts", B),
            ("Add addresses", X),
        ],
        Page::HostOptions => &[
            ("Host options", 0),
            ("New profile", R),
            ("Edit profile", Y),
            ("Rename profile", L),
            ("Delete profile", X),
            ("Check host", ZL),
        ],
        Page::Applications => &[
            ("Applications", 0),
            ("Host settings", R),
            ("Refresh", Y),
            ("Search", ZL),
            ("Manage profiles", ZR),
        ],
        Page::HostSettings => &[
            ("Applications", L),
            ("Host settings", 0),
            ("New profile", ZR),
            ("Edit profile", Y),
            ("Rename profile", ZL),
            ("Delete profile", X),
        ],
    }
}

/// The Switch keeps one sidebar across the connected tabs. Only the key that
/// changes tabs differs.
fn entries(page: Page, switch_picker: bool) -> Vec<(&'static str, u64)> {
    if switch_picker && page == Page::HostSettings {
        let mut entries = sidebar(Page::Applications).to_vec();
        entries[0].1 = L;
        entries[1].1 = 0;
        return entries;
    }
    sidebar(page).to_vec()
}

fn favorite_host(host: &artemis_library::Host) -> String {
    let name = if host.hostname.trim().is_empty() {
        super::address_name(host.preferred_address())
    } else {
        &host.hostname
    };
    label(name, 72)
}

fn confirmation(prompt: &super::Prompt, model: Model<'_>) -> Confirmation {
    // The renderer has three lines. Keep warnings visible even for long names.
    let message = match &prompt.effect {
        Effect::Quit { app_id, .. } => {
            let name = prompt
                .quit_app
                .as_ref()
                .map(|a| label(&a.name, 64))
                .unwrap_or_else(|| format!("App #{app_id}"));
            format!("End this PC session?\n{name}\nUnsaved work may be lost.")
        }
        Effect::OpenFavorite { app, .. } => {
            let host = prompt.favorite_host.as_deref().map(favorite_host).unwrap_or_default();
            format!("Launch this application?\n{}  /  {}", label(&host, 24), label(&app.name, 34))
        }
        Effect::Launch(action) => {
            let verb = if action.resume { "Resume" } else { "Launch" };
            format!("{verb} this application?\n{}", label(&action.app.name, 64))
        }
        Effect::Profile { .. } => {
            let name = prompt
                .profile
                .as_deref()
                .and_then(|id| model.profiles.get(id))
                .map(|p| label(&p.name, 64))
                .unwrap_or_default();
            format!("Delete this profile?\n{name}")
        }
        Effect::RetryForgotten(address) => format!(
            "Replace the saved host certificate?\n{}\nVerify the PIN on the host.",label(super::address_name(address),64)
        ),
        Effect::Pair(_) => "Pair again with this host?\nVerify the PIN on the host.".into(),
        Effect::VerifyRoute { address, provider, pair, .. } => format!(
            "VPN peer changed. Trust this route?\n{}  /  {}\n{}",
            label(provider, 16), label(super::address_name(address), 24),
            if *pair { "Pair by PIN on this host." } else { "Verify the saved certificate." }
        ),
        Effect::ImportSettings(source) => format!(
            "Copy settings, hosts and profiles?\n{}\nNo keys copied. PIN required.",
            source.directory()
        ),
        Effect::ImportIdentity { source, .. } => format!(
            "Copy the {} private key\nand certificate for this host?\nPairing still requires a PIN.",
            source.directory()
        ),
        Effect::DeleteHost(_) => "Delete this saved host\nand its favorites?".into(),
        _ => prompt.label.clone(),
    };
    Confirmation {
        message,
        cancel: "B  Cancel".into(),
        accept: "A  Confirm".into(),
    }
}

impl Browser {
    /// Applications for optional cover art, in the exact same order as
    /// display().rows. Controls, the profile row and pagination have no app.
    pub fn grid_apps<'a>(&self, model: Model<'a>) -> Vec<Option<&'a App>> {
        if self.page != Page::Applications {
            return vec![];
        }
        self.rows(model)
            .into_iter()
            .map(|row| match row {
                Row::App(app) => Some(app),
                _ => None,
            })
            .collect()
    }

    pub fn display(&self, model: Model<'_>, status: &str) -> Screen {
        let status = label(
            if status.trim().is_empty() {
                self.notice
            } else {
                status
            },
            128,
        );
        // The one status with a second action. Lead with both keys so each
        // draws as a glyph, then the text.
        let retry = status == "Host unavailable.    Y  Retry    B  Cancel";
        let footer = |default: &str| {
            if status.is_empty() {
                default.to_owned()
            } else if retry {
                "B  Cancel       Y  Retry       Host unavailable.".into()
            } else if let Some(task) = status.strip_suffix("    B  Cancel").filter(|s| {
                // Only fixed application prompts may supply a button hint.
                // Keep server notices and error text opaque.
                matches!(
                    *s,
                    "Discovering hosts..."
                        | "Checking host..."
                        | "Checking connection..."
                        | "Testing download speed..."
                        | "Checking the running app..."
                        | "Verifying host certificate..."
                        | "Sending wake packets..."
                        | "Loading applications..."
                        | "Testing address..."
                        | "Waiting for remote access..."
                        | "Waiting for Wi-Fi..."
                        | "Waiting for VPN..."
                        | "Waiting for Aria Link..."
                        | "Host unavailable. Retrying..."
                ) || (s.starts_with("Connecting to ") && s.ends_with("..."))
                    || s.strip_prefix("Checking connection... ")
                        .is_some_and(|rest| {
                            rest.split_once(" / ").is_some_and(|(a, b)| {
                                !a.is_empty()
                                    && !b.is_empty()
                                    && a.len() <= 2
                                    && b.len() <= 2
                                    && a.bytes().all(|c| c.is_ascii_digit())
                                    && b.bytes().all(|c| c.is_ascii_digit())
                            })
                        })
            }) {
                // Back cancels the active job. Put its logical key in the
                // physical Back target for the swap-aware glyph renderer.
                format!("B  Cancel       {task}")
            } else if status == "Another app is running. Press - to quit it first." {
                "B  Back       Another app is running. Press \u{e0f0} to quit it first.".into()
            } else {
                format!("B  Back       {status}")
            }
        };
        if let Some(web) = self.web_config() {
            let qr_only = cfg!(target_os = "horizon");
            let mut screen = Screen::rows(
                "Host web configuration",
                [if qr_only {
                    "Scan the code with your phone"
                } else {
                    "Open in browser"
                }],
            );
            screen.rows[0].disabled = qr_only;
            // console_url validates an ASCII authority and port. Even if the
            // platform cannot open a web applet the QR stays on this page.
            let lines: Vec<_> = web.url.as_bytes().chunks(46).collect();
            let slots = lines.len().div_ceil(2);
            screen
                .rows
                .extend(lines.chunks(2).enumerate().map(|(i, pair)| Item {
                    label: String::from_utf8_lossy(&pair.join(&b'\n')).into_owned(),
                    disabled: true,
                    continued: i + 1 < slots,
                    ..Item::default()
                }));
            screen.set_qr(Some(&web.url));
            screen.footer_status = true;
            screen.footer = footer("B  Back       Scan the code with your phone");
            return screen;
        }
        let rows = self.rows(model);
        let host = model.hosts.list().get(self.host);
        let host_name = host
            .map(|h| {
                label(
                    if h.hostname.is_empty() {
                        super::address_name(h.preferred_address())
                    } else {
                        &h.hostname
                    },
                    64,
                )
            })
            .unwrap_or_default();
        let mut title = match self.page {
            Page::Hosts => "AriaNX".to_owned(),
            Page::ImportSettings => "Import settings".to_owned(),
            Page::Favorites => "Favorites".to_owned(),
            Page::Discovery => "Find a host".to_owned(),
            Page::HostOptions | Page::Applications | Page::HostSettings => {
                format!("AriaNX  /  {host_name}")
            }
        };
        if self.page == Page::Applications {
            if let Some(selected) = host.and_then(|h| model.selected_profile(h)) {
                title.push_str(&format!("  /  {}", label(&selected.name, 32)));
            }
            if !self.filter.is_empty() {
                title.push_str(&format!("  /  Search  {}", label(&self.filter, 64)));
            }
            if rows.len() <= 1 {
                title.push_str("  /  No matching apps");
            }
        }
        let mut screen = Screen::rows(
            title,
            rows.iter().map(|row| {
                let mut item = Item::default();
                item.label = match *row {
                    Row::Host(i) => {
                        let h = &model.hosts.list()[i];
                        item.detail = label(
                            if self.host == i {
                                self.status_address(h)
                            } else {
                                super::address_name(h.preferred_address())
                            },
                            260,
                        );
                        if h.hostname.is_empty() {
                            "Unnamed host".into()
                        } else {
                            label(&h.hostname, 96)
                        }
                    }
                    Row::Favorite(index, favorite) => {
                        item.favorite = true;
                        item.detail = favorite_host(&model.hosts.list()[index]);
                        label(&favorite.name, 128)
                    }
                    Row::Subnet(i) => {
                        let s = &self.subnets[i];
                        item.detail = label(&s.via, 64);
                        format!("Tailscale  /  {}", label(&s.cidr, 24))
                    }
                    Row::Manual => "Add addresses".into(),
                    Row::Discover => {
                        item.detail = match self.scan {
                            super::Scan::Searching => "Discovering hosts...".into(),
                            super::Scan::Empty => "No hosts found. Try Scan again.".into(),
                            _ => String::new(),
                        };
                        "Discover".into()
                    }
                    Row::Import => "Import settings".into(),
                    Row::Candidate(i) => {
                        let c = &self.candidates[i];
                        item.detail = if c.is_usb() {
                            "Direct cable".into()
                        } else {
                            label(super::address_name(&c.target_address), 260)
                        };
                        let route = if c.is_usb() {
                            "USB"
                        } else if c.is_direct() {
                            "LAN"
                        } else if c.provider_id.eq_ignore_ascii_case("tailscale") {
                            "Tailscale"
                        } else {
                            &c.provider_id
                        };
                        format!("{}  {}", label(route, 32), label(&c.display_name, 96))
                    }
                    Row::Connect => {
                        if let Some(h) = host {
                            item.detail = label(self.status_address(h), 260);
                        }
                        self.connect_label()
                    }
                    Row::Addresses => "Addresses".into(),
                    Row::Identities => "Import identity".into(),
                    Row::Address(i) => self.address_label(model, i),
                    Row::Endpoint(_, title) => title.into(),
                    #[cfg(feature = "switch-private-tests")]
                    Row::CombinationTest => "Combination Test".into(),
                    Row::CheckHost => "Check host".into(),
                    Row::Wake => "Wake on LAN".into(),
                    Row::WakeMac => {
                        item.detail = self.wake_mac(model);
                        "Wake-on-LAN MAC".into()
                    }
                    Row::Pair => "Pair again".into(),
                    Row::ImportSettings(source) => source.directory().into(),
                    Row::ImportIdentity(source) => {
                        item.detail = "Before first pairing".into();
                        format!("Import identity from {}", source.directory())
                    }
                    Row::MoveHostUp(to) => {
                        item.disabled = to.is_none();
                        "Move host up".into()
                    }
                    Row::MoveHostDown(to) => {
                        item.disabled = to.is_none();
                        "Move host down".into()
                    }
                    Row::Rename => "Rename host".into(),
                    Row::Delete => "Delete saved host".into(),
                    Row::Profile => {
                        let profile = host
                            .and_then(|h| model.selected_profile(h))
                            .map(|p| label(&p.name, 96))
                            .unwrap_or_else(|| "Global settings".into());
                        if self.page == Page::Applications {
                            format!("Profile  {profile}")
                        } else {
                            item.detail = profile;
                            "Stream profile".into()
                        }
                    }
                    Row::ConnectionTest => {
                        item.detail = "Ping, jitter and download speed".into();
                        "Test connection".into()
                    }
                    Row::App(app) => {
                        item.favorite = host.is_some_and(|h| h.is_favorite(app.id));
                        item.running = model.apps.is_some_and(|s| s.running(app));
                        label(&app.name, 128)
                    }
                    Row::More(_) => "Load more apps".into(),
                    Row::Web => {
                        item.detail = "Show QR code".into();
                        "Web configuration".into()
                    }
                    Row::Disconnect => {
                        if let Some(session) = model.apps {
                            item.detail = format!(
                                "Active address · {}",
                                label(super::address_name(session.address), 256)
                            );
                        }
                        "Disconnect".into()
                    }
                };
                item
            }),
        );
        if rows.is_empty() {
            screen.rows.push(Item {
                label: match self.page {
                    Page::Hosts => "No saved hosts. Choose Add host or Discover.",
                    Page::Favorites => "No favorites yet.",
                    Page::Discovery => "No hosts found. Try Scan again.",
                    _ => "Connection closed.",
                }
                .into(),
                disabled: true,
                ..Item::default()
            });
        }
        if self.page == Page::Applications {
            screen.applications(matches!(rows.last(), Some(Row::More(_))));
        } else if self.page == Page::Favorites && !rows.is_empty() {
            screen.favorites(model.hosts.list().iter().map(|h| h.favorites.len()));
        }
        screen.selected = self.cursor(&rows);
        screen.focus_tab_swipes = true;
        screen.tab_focus = self.sidebar_focus;
        screen.tab_bottom = self.sidebar_bottom;
        screen.tabs = entries(self.page, self.switch_picker)
            .iter()
            .map(|entry| entry.0.into())
            .collect();
        if self.page == Page::Hosts && rows.is_empty() {
            screen.tabs[3] = "Import settings".into();
        }
        screen.tab = usize::from(self.page == Page::HostSettings);
        // Two tabs, then actions. Keep them visibly apart.
        if matches!(self.page, Page::Applications | Page::HostSettings) {
            screen.sidebar_separator = Some(2);
        }
        if let Some(tabs) = self.main_tabs {
            screen.tabs = tabs
                .items()
                .map(|item| match item {
                    Tab::Favorites => "Favorites".into(),
                    Tab::Host(i) => model
                        .hosts
                        .list()
                        .get(i)
                        .map(favorite_host)
                        .unwrap_or_default(),
                    Tab::Add => "Add host".into(),
                    Tab::AriaLink => "Aria Link".into(),
                    Tab::Settings(_, name) => name.into(),
                    Tab::Benchmarks => "Benchmarks".into(),
                    Tab::About => "About".into(),
                })
                .collect();
            screen.tab = tabs.active(self);
            screen.sidebar_separator = tabs.items().position(|t| t == Tab::Add).filter(|&n| n > 0);
            screen.title = "AriaNX".into();
        }
        if self.identities {
            screen.title = "Import identity".into();
        }
        if self.addresses {
            screen.title = self
                .selected_address
                .map_or_else(|| "Addresses".into(), |i| self.address_label(model, i));
        }
        let hints = match self.page {
            Page::HostOptions if self.main_tabs.is_some() && !self.submenu() => "B  Tabs     L/R Sections     A  Select     ZL  Check host",
            Page::Favorites if self.main_tabs.is_some() => "B  Tabs     L/R Sections     A  Launch     Y  Unstar",
            Page::HostOptions if self.submenu()=>"B  Back     A  Select",
            Page::ImportSettings => "B  Back     A  Select",
            Page::Hosts if rows.is_empty() => "B  Exit    X  Add    Y  Discover    R  Import settings    -  Settings    ZL  About",
            Page::Hosts => "B  Exit    A  Connect    X  Add    Y  Discover    ZR  Favorites    R  Options    -  Settings    ZL  About",
            Page::Favorites => "B  Back     A  Launch     Y  Unstar",
            Page::Discovery if self.main_tabs.is_some() => "B  Tabs     L/R Sections     A  Select     X  Add addresses     Y  Scan again",
            Page::Discovery => "B  Back     A  Add host     X  Add addresses     Y  Scan again",
            Page::Applications if screen.rows.get(screen.selected).is_some_and(|row| row.running) =>
                "B  Back     A  Select     X  Favorite     Y  Refresh     -  End session",
            Page::Applications => "B  Disconnect     A  Select     X  Favorite     Y  Refresh     L/R  Tabs",
            Page::HostOptions => "B  Back     A  Select     ZL  Check host     R  New profile     Y  Edit     L  Rename     X  Delete profile",
            Page::HostSettings if self.switch_picker => "B  Back     A  Select     L/R  Tabs",
            Page::HostSettings => "B  Back     A  Select     R  New profile     Y  Edit     L  Rename     X  Delete profile",
        };
        screen.footer_status = !status.is_empty() && !retry;
        screen.footer = footer(if self.sidebar_focus.is_some() {
            if self.main_tabs.is_some() {
                "B  Exit       L/R Sections       A  Select"
            } else {
                "B  Back       A  Select"
            }
        } else {
            hints
        });
        screen.end_session_touch = self.page == Page::Applications
            && self.sidebar_focus.is_none()
            && status.is_empty()
            && screen
                .rows
                .get(screen.selected)
                .is_some_and(|row| row.running);
        screen.confirmation = self.prompt.as_ref().map(|p| confirmation(p, model));
        screen
    }

    pub fn tab_focus(&self) -> Option<usize> {
        self.sidebar_focus
    }

    /// Settings shares the root sidebar and can scroll it while the browser is paused.
    pub fn restore_tab_bottom(&mut self, bottom: Option<usize>) {
        self.sidebar_bottom = bottom;
    }

    /// Graphical pad navigation. Touch and text-mode shortcuts bypass sidebar
    /// focus. Pass the currently rendered page so grid columns match its layout.
    pub fn controller(
        &mut self,
        keys: u64,
        model: Model<'_>,
        screen: &mut Screen,
    ) -> Option<Effect> {
        let keys = keys | ((keys >> 4 | keys >> 8) & 0xf000);
        self.route(keys, model, Some(screen))
    }

    pub(super) fn navigate(
        &mut self,
        keys: u64,
        model: Model<'_>,
        screen: &mut Screen,
    ) -> Option<Effect> {
        let count = screen.tabs.len();
        if count == 0 {
            return self.input(keys, model);
        }
        let current_tab = screen.tab.min(count - 1);
        if self.main_tabs.is_some() && !self.submenu() && matches!(keys, L | R) {
            let from = self.sidebar_focus.unwrap_or(current_tab);
            let next = (from + if keys == L { count - 1 } else { 1 }) % count;
            return self.touch(Action::Tab(next), model);
        }
        // The connected tabs switch from the content and from the sidebar.
        if matches!(self.page, Page::Applications | Page::HostSettings) && matches!(keys, L | R) {
            self.sidebar_focus = None;
            return self.input(keys, model);
        }
        if keys & B != 0 && self.main_tabs.is_some() {
            return self.root_back(current_tab);
        }
        if let Some(index) = self.sidebar_focus {
            if keys & (A | RIGHT | UP | DOWN) != 0 && screen.reveal_tab(index) != screen.tab_bottom
            {
                self.sidebar_bottom = screen.reveal_tab(index);
                return None;
            }
            if keys == MINUS && matches!(self.page, Page::Applications | Page::HostSettings) {
                return None;
            }
            if keys & B != 0 {
                // Both panes belong to the same AppListView in Borealis.
                if self.page == Page::HostSettings {
                    self.go(Page::Applications);
                }
                return self.input(B, model);
            }
            if keys & (UP | DOWN | L | R) != 0 {
                let step = if keys & (UP | L) != 0 { count - 1 } else { 1 };
                let next = (index + step) % count;
                self.sidebar_focus = Some(next);
                self.sidebar_bottom = screen.reveal_tab(next);
                return None;
            }
            if keys & LEFT != 0 {
                return None;
            }
            if keys & RIGHT != 0 {
                if self.main_tabs.is_some() {
                    if index == current_tab {
                        self.sidebar_focus = None;
                        return None;
                    }
                    return self.touch(Action::Tab(index), model);
                }
                // Right enters content. It must never run an action such as
                // Wake or Unstar just because the shortcut has focus.
                if index > 1 || !matches!(self.page, Page::Applications | Page::HostSettings) {
                    self.sidebar_focus = None;
                    return None;
                }
                return self.touch(Action::Tab(index), model);
            }
            if keys == A {
                return self.touch(Action::Tab(index), model);
            }
            // A content shortcut must never affect a different host while
            // the user is browsing destinations in the sidebar.
            if self.main_tabs.is_some() {
                return None;
            }
            return self.input(keys, model);
        }

        if self.page == Page::Applications && keys == MINUS {
            // The protocol cancels a session, not an arbitrary process. A
            // card shortcut may only refer to that exact running app.
            let rows = self.rows(model);
            let current = self.cursor(&rows);
            let session = model.apps?;
            if session.info.current_game != 0
                && (screen.selected != current
                    || !matches!((rows.get(current), screen.rows.get(current)), (Some(Row::App(app)), Some(tile)) if tile.running && session.running(app) && tile.label == label(&app.name,128)))
            {
                self.notice = "Select the running app to quit it.";
                return None;
            }
            return self.quit(model);
        }
        let direction = keys & (UP | DOWN | LEFT | RIGHT);
        if keys & B != 0 {
            self.sidebar_bottom = screen.reveal_tab(current_tab);
            self.sidebar_focus = Some(current_tab);
            return None;
        }
        if direction != 0 && screen.rows.iter().all(|row| row.disabled) {
            self.sidebar_bottom = None;
            // In particular, a fresh installation has no focusable host row.
            self.sidebar_focus = Some(if direction & UP != 0 {
                count - 1
            } else {
                1.min(count - 1)
            });
            return None;
        }
        if direction != 0 && screen.layout == artemis_display::Layout::Grid {
            let old = screen.selected;
            let action = screen.buttons(direction)?;
            if direction != LEFT || action != Action::Focus(old) {
                return self.touch(action, model);
            }
            // A left step saturated at this row's first tile.
        }
        if direction == LEFT {
            self.sidebar_bottom = screen.reveal_tab(current_tab);
            self.sidebar_focus = Some(current_tab);
            return None;
        }
        self.input(keys, model)
    }

    fn root_back(&mut self, active: usize) -> Option<Effect> {
        if self.sidebar_focus.is_some() {
            return Some(Effect::Exit);
        }
        self.sidebar_bottom = self
            .sidebar_bottom
            .map(|bottom| Screen::tab_bottom_for(bottom, active));
        self.sidebar_focus = Some(active);
        None
    }

    /// Use the same validation and confirmation path for controller and touch.
    /// Never turn a second tap on a grid tile into confirmation of its prompt.
    pub fn touch(&mut self, action: Action, model: Model<'_>) -> Option<Effect> {
        if action == Action::Back && self.submenu() {
            return self.input(B, model);
        }
        if action == Action::Back && self.prompt.is_none() && self.web.is_none() {
            if let Some(tabs) = self.main_tabs {
                return self.root_back(tabs.active(self));
            }
        }
        let previous_focus = self.sidebar_focus;
        if !matches!(action, Action::ScrollTabs(_)) {
            self.sidebar_focus = None;
        }
        match action {
            Action::Back => return self.input(B, model),
            Action::Buttons(keys) => return self.input(keys, model),
            Action::Confirm => {
                self.prompt.as_ref()?;
                return self.input(A, model);
            }
            _ => (),
        }
        if self.prompt.is_some() {
            return None;
        }
        if matches!(self.page, Page::Applications | Page::HostSettings)
            && (self.host >= model.hosts.list().len() || !model.apps.is_some_and(|s| s.info.paired))
        {
            self.saved(0);
            self.notice = "Connection closed.";
            return Some(Effect::Disconnect);
        }
        if self.web.is_some() {
            return if action == Action::Activate(0) {
                self.input(A, model)
            } else {
                None
            };
        }
        if let Action::ScrollTabs(index) = action {
            let count = self.main_tabs.map_or_else(
                || entries(self.page, self.switch_picker).len(),
                |tabs| tabs.items().count(),
            );
            if index < count {
                if self.sidebar_focus.is_none() {
                    let active = self.main_tabs.map_or_else(
                        || usize::from(self.page == Page::HostSettings),
                        |tabs| tabs.active(self),
                    );
                    self.sidebar_focus = Some(active.clamp(index.saturating_sub(6), index));
                }
                self.sidebar_bottom = Some(index);
            }
            return None;
        }
        if let Action::Tab(i) = action {
            if let Some(tabs) = self.main_tabs {
                let bottom = self
                    .sidebar_bottom
                    .or(previous_focus)
                    .unwrap_or_else(|| tabs.active(self));
                return self.activate_main(tabs, i, bottom, model);
            }
            self.sidebar_bottom = None;
            let key = entries(self.page, self.switch_picker).get(i)?.1;
            // Refresh, Search and Manage profiles belong to the app list.
            if self.switch_picker && self.page == Page::HostSettings && i > 1 {
                self.go(Page::Applications);
            }
            return self.input(key, model);
        }
        let i = match action {
            Action::Focus(i) | Action::Activate(i) | Action::Favorite(i) => i,
            _ => return None,
        };
        let rows = self.rows(model);
        let row = rows.get(i)?;
        if matches!(action, Action::Favorite(_))
            && !matches!(row, Row::App(_) | Row::Favorite(_, _))
        {
            return None;
        }
        self.notice = "";
        if self.page == Page::Hosts {
            if self.host != i {
                self.clear_status();
            }
            self.host = i;
        } else {
            self.row = i;
        }
        self.focus = match row {
            Row::App(app) => Some((*app).clone()),
            _ => None,
        };
        match action {
            Action::Activate(_) => self.input(A, model),
            Action::Favorite(_) => {
                self.input(if self.page == Page::Favorites { Y } else { X }, model)
            }
            _ => None,
        }
    }
}
