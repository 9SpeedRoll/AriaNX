//! Keep the root Switch destinations visible while editing global settings.
//! Only the browser interprets host indices. Settings owns its draft until
//! leaving the form succeeds, including any discard confirmation.
use super::*;
use std::ops::Range;

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub(super) enum Destination {
    Browser(usize),
    #[cfg(all(feature = "switch-usb-probe", target_os = "horizon"))]
    Usb(aria_usb_link::Link),
    Benchmarks,
    About,
}

#[derive(Default)]
pub(super) struct Sidebar {
    tabs: Vec<String>,
    settings: Range<usize>,
    order: Vec<usize>,
    aria_link: Option<usize>,
    benchmarks: Option<usize>,
    #[cfg(feature = "switch-usb-probe")]
    pub(super) open_aria_link: bool,
    focus: Option<usize>,
    pub(super) bottom: Option<usize>,
    active: bool,
    pub(super) destination: Option<Destination>,
}

impl Sidebar {
    pub(super) fn new(ui: &crate::console::Console) -> Self {
        let Some(settings) = ui.browser().switch_settings_tabs() else {
            return Self::default();
        };
        let page = ui.page();
        Self {
            tabs: page.tabs,
            bottom: page.tab_bottom,
            settings,
            order: ui.browser().switch_settings_order(),
            aria_link: ui.browser().switch_aria_link_tab(),
            benchmarks: ui.browser().switch_benchmarks_tab(),
            ..Self::default()
        }
    }

    pub(super) fn disable(&mut self) {
        self.active = false;
        self.tabs.clear();
        self.focus = None;
    }

    pub(super) fn display(&mut self, menu: &Preferences) -> Page {
        let mut page = menu.display();
        let visible = !self.tabs.is_empty()
            && self.tabs.len() == self.settings.end + 1 + usize::from(self.benchmarks.is_some())
            && menu.dialog.is_none()
            && !page.tabs.is_empty()
            && page.tabs.len() == self.settings.len();
        self.active = visible && page.confirmation.is_none();
        if !visible {
            return page;
        }
        let Some(offset) = self.order.iter().position(|&tab| tab == page.tab) else {
            self.active = false;
            return page;
        };
        page.tabs.clone_from(&self.tabs);
        page.tab = self.settings.start + offset;
        page.sidebar_separator = self
            .aria_link
            .unwrap_or(self.settings.start)
            .checked_sub(1)
            .filter(|&i| i > 0);
        page.tab_focus = self.focus;
        page.tab_bottom = self.bottom;
        // Preserve the tab viewport, but leave input and help to the dialog.
        if !self.active {
            return page;
        }
        page.focus_tab_swipes = true;
        let [accept, back, ..] = menu.menu.buttons();
        // Keep the original physical Plus caption and touch region. A
        // status/error in place of the standard help is left untouched.
        if let Some((help, save)) = page.footer.rsplit_once("  + ") {
            let label = |key| menu.catalog.as_deref().map_or(key, |c| c.frontend(key));
            if self.focus.is_some() {
                page.footer = format!(
                    "{back} {}  L/R Sections  {accept} {}  + {save}",
                    label("Back"),
                    label("Select")
                );
            } else if let Some((_, rest)) = help.split_once("  ") {
                page.footer = format!("{back} {}  {rest}  + {save}", label("Tabs"));
            }
        }
        page
    }

    /// None consumes a sidebar movement without changing the draft.
    pub(super) fn route(
        &mut self,
        action: Action,
        page: &Page,
        library: &Library,
    ) -> Option<Action> {
        if !self.active {
            return Some(action);
        }
        let index = match action {
            Action::ScrollTabs(i) => {
                if i < self.tabs.len() {
                    self.focus
                        .get_or_insert(page.tab.clamp(i.saturating_sub(6), i));
                    self.bottom = Some(i);
                }
                return None;
            }
            Action::Tab(i) => i,
            Action::Buttons(u64::MAX) => return Some(action),
            Action::Buttons(_) | Action::Back => {
                let command = match action {
                    Action::Buttons(keys) => physical_command(keys, library),
                    _ => Command::Back,
                };
                let count = self.tabs.len();
                let from = self.focus.unwrap_or(page.tab);
                if matches!(command, Command::Previous | Command::Next) {
                    let step = if matches!(command, Command::Previous) {
                        count - 1
                    } else {
                        1
                    };
                    return self.route(Action::Tab((from + step) % count), page, library);
                }
                let Some(current) = self.focus else {
                    if matches!(command, Command::Back) {
                        self.bottom = page.reveal_tab(page.tab);
                        self.focus = Some(page.tab);
                        return None;
                    }
                    return Some(action);
                };
                if matches!(
                    command,
                    Command::Accept | Command::Right | Command::Up | Command::Down
                ) && page.reveal_tab(current) != self.bottom
                {
                    self.bottom = page.reveal_tab(current);
                    return None;
                }
                match command {
                    Command::Back | Command::Save => return Some(action),
                    Command::Up | Command::Down => {
                        let step = if matches!(command, Command::Up) {
                            count - 1
                        } else {
                            1
                        };
                        let next = (current + step) % count;
                        self.focus = Some(next);
                        self.bottom = page.reveal_tab(next);
                        return None;
                    }
                    Command::Accept | Command::Right => current,
                    _ => return None,
                }
            }
            _ => {
                // A tap/drag on the form immediately returns to content.
                self.focus = None;
                return Some(action);
            }
        };
        if index >= self.tabs.len() {
            return None;
        }
        #[cfg(feature = "switch-usb-probe")]
        if self.aria_link == Some(index) {
            self.open_aria_link = true;
            return None;
        }
        if self.settings.contains(&index) {
            let bottom = self.bottom.or(self.focus).unwrap_or(page.tab);
            self.bottom = Some(Page::tab_bottom_for(bottom, index));
            self.focus = None;
            return Some(Action::Tab(self.order[index - self.settings.start]));
        }
        self.destination = Some(if self.benchmarks == Some(index) {
            Destination::Benchmarks
        } else if index + 1 == self.tabs.len() {
            Destination::About
        } else {
            Destination::Browser(index)
        });
        Some(Action::Back)
    }
}
