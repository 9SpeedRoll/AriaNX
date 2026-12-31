//! The root Switch sidebar follows MainTabs::refillTabs. A host's display
//! name is data, never a command or translation key.
use super::{Browser, Effect, Model, Page};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Tab {
    Favorites,
    Host(usize),
    Add,
    AriaLink,
    Settings(usize, &'static str),
    Benchmarks,
    About,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct MainTabs {
    favorites: bool,
    hosts: usize,
    mesh: bool,
    aria_link: bool,
    developer: bool,
    benchmarks: bool,
}

impl MainTabs {
    fn new(
        model: Model<'_>,
        mesh: bool,
        aria_link: bool,
        developer: bool,
        benchmarks: bool,
    ) -> Self {
        let hosts = model.hosts.list();
        Self {
            favorites: hosts.iter().any(|h| !h.favorites.is_empty()),
            hosts: hosts.len(),
            mesh,
            aria_link,
            developer,
            benchmarks,
        }
    }

    pub(crate) fn items(self) -> impl Iterator<Item = Tab> {
        self.favorites
            .then_some(Tab::Favorites)
            .into_iter()
            .chain((0..self.hosts).map(Tab::Host))
            .chain([Tab::Add])
            .chain(self.aria_link.then_some(Tab::AriaLink))
            // Keep form indices in artemis_ui::Page::visible order. Only
            // the graphical sidebar groups Mesh with the other connections.
            .chain(self.mesh.then_some(Tab::Settings(4, "Mesh Network")))
            .chain([
                Tab::Settings(0, "Video & Performance"),
                Tab::Settings(1, "Controls & Input"),
                Tab::Settings(2, "Advanced"),
                Tab::Settings(3, "General"),
            ])
            .chain(self.developer.then_some(Tab::Settings(
                4 + usize::from(self.mesh),
                "Developer Options",
            )))
            .chain(self.benchmarks.then_some(Tab::Benchmarks))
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
        self.prepare_switch_with_usb(model, mesh, false);
    }

    pub fn prepare_switch_with_usb(&mut self, model: Model<'_>, mesh: bool, aria_link: bool) {
        self.prepare_switch_with_options(model, mesh, aria_link, false);
    }

    /// Only the Switch client has the page behind this destination.
    pub fn show_benchmarks(&mut self, show: bool) {
        self.benchmarks = show;
    }

    /// Use the committed visibility setting for the browser and its settings sidebar.
    pub fn prepare_switch_with_options(
        &mut self,
        model: Model<'_>,
        mesh: bool,
        aria_link: bool,
        developer: bool,
    ) {
        self.switch_picker = true;
        let tabs = MainTabs::new(model, mesh, aria_link, developer, self.benchmarks);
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
        let count = tabs
            .items()
            .filter(|t| matches!(t, Tab::Settings(..)))
            .count();
        Some(first..first + count)
    }

    pub fn switch_benchmarks_tab(&self) -> Option<usize> {
        self.main_tabs?.items().position(|t| t == Tab::Benchmarks)
    }

    pub fn switch_aria_link_tab(&self) -> Option<usize> {
        self.main_tabs?.items().position(|t| t == Tab::AriaLink)
    }

    /// Logical form indices, in the same order as switch_settings_tabs().
    pub fn switch_settings_order(&self) -> Vec<usize> {
        self.main_tabs
            .into_iter()
            .flat_map(MainTabs::items)
            .filter_map(|t| match t {
                Tab::Settings(index, _) => Some(index),
                _ => None,
            })
            .collect()
    }

    pub fn host_name_tab(&self, index: usize) -> bool {
        self.main_tabs.is_some_and(|tabs| {
            let start = usize::from(tabs.favorites);
            (start..start + tabs.hosts).contains(&index)
        })
    }

    /// Follow the same host after a successful save. Keep its status and focused action.
    pub fn host_moved(&mut self, index: usize) {
        let Some(tabs) = self.main_tabs else {
            return;
        };
        let bottom = self.sidebar_bottom.unwrap_or_else(|| tabs.active(self));
        self.host = index;
        self.sidebar_bottom = Some(artemis_display::Page::tab_bottom_for(
            bottom,
            tabs.active(self),
        ));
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
        bottom: usize,
        model: Model<'_>,
    ) -> Option<Effect> {
        let current = MainTabs::new(
            model,
            tabs.mesh,
            tabs.aria_link,
            tabs.developer,
            tabs.benchmarks,
        );
        if tabs != current {
            self.notice = "Host, app or profile changed. Please choose again.";
            return None;
        }
        let item = tabs.items().nth(index)?;
        self.notice = "";
        self.sidebar_bottom = Some(artemis_display::Page::tab_bottom_for(bottom, index));
        match item {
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
            Tab::AriaLink => return Some(Effect::AriaLink),
            Tab::Settings(index, _) => return Some(Effect::SettingsTab(index)),
            Tab::Benchmarks => return Some(Effect::Benchmarks),
            Tab::About => return Some(Effect::About),
        }
        None
    }
}
