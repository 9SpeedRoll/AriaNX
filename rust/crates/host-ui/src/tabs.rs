//! The root Switch sidebar follows MainTabs::refillTabs. A host's display
//! name is data, never a command or translation key.
use super::{Browser, Effect, Model, Page};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Tab {
    Favorites,
    Host(usize),
    Add,
    Settings(usize, &'static str),
    About,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct MainTabs {
    favorites: bool,
    hosts: usize,
    mesh: bool,
}

impl MainTabs {
    fn new(model: Model<'_>, mesh: bool) -> Self {
        let hosts = model.hosts.list();
        Self {
            favorites: hosts.iter().any(|h| !h.favorites.is_empty()),
            hosts: hosts.len(),
            mesh,
        }
    }

    pub(crate) fn items(self) -> impl Iterator<Item = Tab> {
        self.favorites
            .then_some(Tab::Favorites)
            .into_iter()
            .chain((0..self.hosts).map(Tab::Host))
            .chain([Tab::Add])
            .chain(
                [
                    "Video",
                    "Controls & Input",
                    "Performance",
                    "General",
                    "Mesh Network",
                    "Developer Options",
                ]
                .into_iter()
                .filter(move |&name| self.mesh || name != "Mesh Network")
                .enumerate()
                .map(|(i, name)| Tab::Settings(i, name)),
            )
            .chain([Tab::About])
    }

    pub(crate) fn active(self, browser: &Browser) -> usize {
        let first = usize::from(self.favorites);
        match browser.page {
            Page::Favorites => 0,
            Page::HostOptions => first + browser.host,
            _ => first + self.hosts,
        }
    }
}

impl Browser {
    /// Enable the Switch shell before rendering a graphical browser frame.
    /// The text console retains its own saved-host list and direct shortcuts.
    pub fn prepare_switch(&mut self, model: Model<'_>, mesh: bool) {
        self.switch_picker = true;
        let tabs = MainTabs::new(model, mesh);
        let choose_host = self.page == Page::Hosts
            || (self.page == Page::HostOptions && self.host >= tabs.hosts)
            || (self.page == Page::Favorites && !tabs.favorites);
        if self.prompt.is_none() && self.web.is_none() && choose_host {
            self.host = self.host.min(tabs.hosts.saturating_sub(1));
            self.go(if tabs.hosts == 0 {
                Page::Discovery
            } else {
                Page::HostOptions
            });
            self.sidebar_focus = None;
        }
        let next = matches!(
            self.page,
            Page::HostOptions | Page::Discovery | Page::Favorites
        )
        .then_some(tabs);
        if self.main_tabs != next {
            self.sidebar_focus = None;
            self.sidebar_bottom = None;
        }
        self.main_tabs = next;
    }

    /// Settings occupy a contiguous part of the graphical root sidebar.
    /// Never identify a destination by its localized label or a host name.
    pub fn switch_settings_tabs(&self) -> Option<std::ops::Range<usize>> {
        let tabs = self.main_tabs?;
        let first = tabs.items().position(|t| matches!(t, Tab::Settings(..)))?;
        let about = tabs.items().position(|t| t == Tab::About)?;
        Some(first..about)
    }

    pub fn host_name_tab(&self, index: usize) -> bool {
        self.main_tabs.is_some_and(|tabs| {
            let start = usize::from(tabs.favorites);
            (start..start + tabs.hosts).contains(&index)
        })
    }

    /// Number of manual controls preceding the untrusted discovery results.
    pub fn add_controls(&self) -> usize {
        match (self.page, self.main_tabs) {
            (Page::Discovery, Some(tabs)) => 2 + usize::from(tabs.hosts == 0),
            _ => 0,
        }
    }

    pub(crate) fn activate_main(
        &mut self,
        tabs: MainTabs,
        index: usize,
        model: Model<'_>,
    ) -> Option<Effect> {
        if tabs != MainTabs::new(model, tabs.mesh) {
            self.notice = "Host, app or profile changed. Please choose again.";
            return None;
        }
        self.notice = "";
        match tabs.items().nth(index)? {
            Tab::Favorites => {
                self.clear_status();
                self.go(Page::Favorites);
            }
            Tab::Host(host) => {
                if self.host != host {
                    self.clear_status();
                }
                self.host = host;
                self.go(Page::HostOptions);
                return Some(Effect::InspectHost(host));
            }
            Tab::Add => self.go(Page::Discovery),
            Tab::Settings(index, _) => return Some(Effect::SettingsTab(index)),
            Tab::About => return Some(Effect::About),
        }
        None
    }
}
