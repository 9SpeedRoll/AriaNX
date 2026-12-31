use super::*;
use std::fmt::Write;

pub(super) fn label(value: &str, width: usize) -> String {
    value
        .chars()
        .filter(|c| !c.is_control())
        .map(|c| if c.is_ascii() { c } else { '?' })
        .take(width)
        .collect()
}

impl Browser {
    /// Plain ASCII with no terminal escape sequences.
    pub fn render(&self, model: Model<'_>) -> String {
        self.draw(model, false)
    }

    /// libnx console variant. Only trusted formatting adds ANSI sequences.
    pub fn render_console(&self, model: Model<'_>) -> String {
        format!("\x1b[2J\x1b[H{}", self.draw(model, true))
    }

    fn draw(&self, model: Model<'_>, ansi: bool) -> String {
        if let Some(web) = &self.web {
            return web.render(ansi);
        }
        let host = model.hosts.list().get(self.host);
        let mut text = String::from("AriaNX\n");
        if !matches!(self.page, Page::Hosts | Page::Discovery | Page::Favorites) {
            if let Some(h) = host {
                let _ = writeln!(
                    text,
                    "{}  {}",
                    label(&h.hostname, 32),
                    label(self.status_address(h), 40)
                );
            }
        }
        if let Some(p) = &self.prompt {
            let message = label(&p.label, 76);
            let _ = writeln!(text, "\n{message}\n\nA Confirm    B Cancel");
            return text;
        }
        let rows = self.rows(model);
        let current = self.cursor(&rows);
        let title = match self.page {
            Page::Hosts => "Saved hosts",
            Page::ImportSettings => "Import settings",
            Page::Favorites => "Favorites",
            Page::HostOptions if self.addresses => "Addresses",
            Page::HostOptions => "Host options",
            Page::Discovery => "Discovered hosts",
            Page::Applications => "[Applications]    Host settings",
            Page::HostSettings => " Applications    [Host settings]",
        };
        let _ = writeln!(text, "\n{title}\n");
        if self.page == Page::Applications {
            if !self.filter.is_empty() {
                let _ = writeln!(text, "Search  {}", label(&self.filter, 60));
            }
            if let Some(session) = model.apps {
                let game = session.info.current_game;
                if game != 0 {
                    let name = session
                        .apps
                        .iter()
                        .find(|a| a.id == game)
                        .map(|a| label(&a.name, 54))
                        .unwrap_or_else(|| format!("#{game}"));
                    let _ = writeln!(text, "Running  {name}");
                }
            }
        }
        let first = current.saturating_sub(12);
        for (i, row) in rows.iter().enumerate().skip(first).take(13) {
            let line = match row {
                Row::Host(index) => {
                    let h = &model.hosts.list()[*index];
                    format!(
                        "{}  {}",
                        label(&h.hostname, 32),
                        label(super::address_name(h.preferred_address()), 40)
                    )
                }
                Row::Favorite(index, favorite) => {
                    let h = &model.hosts.list()[*index];
                    let name = if h.hostname.trim().is_empty() {
                        super::address_name(h.preferred_address())
                    } else {
                        &h.hostname
                    };
                    format!("* {}  /  {}", label(name, 25), label(&favorite.name, 40))
                }
                Row::Subnet(index) => {
                    let s = &self.subnets[*index];
                    format!(
                        "Tailscale  /  {}  /  {}",
                        label(&s.cidr, 24),
                        label(&s.via, 32)
                    )
                }
                Row::Candidate(index) => {
                    let c = &self.candidates[*index];
                    let route = if c.is_usb() {
                        "USB"
                    } else if c.is_direct() {
                        "LAN"
                    } else {
                        &c.provider_id
                    };
                    format!(
                        "[{}] {}  {}",
                        label(route, 12),
                        label(&c.display_name, 22),
                        if c.is_usb() {
                            "Direct cable".to_owned()
                        } else {
                            label(super::address_name(&c.target_address), 34)
                        }
                    )
                }
                Row::Manual => "Add addresses".into(),
                Row::Discover => "Discover".into(),
                Row::Import => "Import settings".into(),
                Row::Connect => self.connect_label(),
                Row::Addresses => "Addresses".into(),
                Row::Identities => "Import identity".into(),
                Row::Address(i) => self.address_label(model, *i),
                Row::Endpoint(_, title) => (*title).into(),
                #[cfg(feature = "switch-private-tests")]
                Row::CombinationTest => "Combination Test".into(),
                Row::CheckHost => "Check host".into(),
                Row::Pair => "Pair again".into(),
                Row::ImportSettings(source) => source.directory().into(),
                Row::ImportIdentity(source) => {
                    format!("Import identity from {}", source.directory())
                }

                Row::Wake => "Wake on LAN".into(),
                Row::WakeMac => format!("Wake-on-LAN MAC  {}", self.wake_mac(model)),
                Row::MoveHostUp(_) => "Move host up".into(),
                Row::MoveHostDown(_) => "Move host down".into(),
                Row::Rename => "Rename host".into(),
                Row::Delete => "Delete host".into(),
                Row::Profile => {
                    let p = host.and_then(|h| model.selected_profile(h));
                    let name = p.map(|p| p.name.as_str()).unwrap_or("Global settings");
                    format!("Stream profile  {}", label(name, 52))
                }
                Row::ConnectionTest => "Test connection".into(),
                Row::App(app) => {
                    let running = model.apps.is_some_and(|s| s.info.current_game == app.id);
                    let favorite = host.is_some_and(|h| h.is_favorite(app.id));
                    format!(
                        "{}{}{}",
                        if favorite { "* " } else { "" },
                        if running { "[Resume] " } else { "" },
                        label(&app.name, 60)
                    )
                }
                Row::More(limit) => format!("Load more apps  (up to {limit})"),
                Row::Web => "Web configuration  /  Show QR code".into(),
                Row::Disconnect => format!(
                    "Disconnect  /  Active address: {}",
                    label(
                        super::address_name(model.apps.map_or("", |s| s.address)),
                        256
                    )
                ),
            };
            let marker = if i == current { ">" } else { " " };
            let _ = writeln!(text, "{marker} {}", label(&line, 74));
        }
        if self.page == Page::Applications && rows.len() <= 1 {
            text.push_str("No matching apps.\n");
        } else if self.page == Page::Favorites && rows.is_empty() {
            text.push_str("No favorites yet.\n");
        } else if rows.is_empty() {
            text.push_str("No hosts found.\n");
        }
        text.push('\n');
        text.push_str(match self.page {
            Page::ImportSettings => "A Select    B Back\n",
            Page::Hosts if rows.is_empty() => "X Add host    Y Discover    R Import settings\n- Settings    ZL About    ZR Favorites    + Exit\n",
            Page::Hosts => "A Connect    X Add host    Y Discover    L Wake    R Host options\n- Settings    ZL About    ZR Favorites    + Exit\n",
            Page::Favorites => "A Launch    Y Unstar    B Back\n",
            Page::Discovery => "A Add selected host    X Add addresses    Y Scan again    B Back\n",
            Page::HostOptions if self.addresses => "A Select    B Back\n",
            Page::HostOptions => "A Select    B Back    ZL Check host\nR New profile    Y Edit    L Rename    X Delete profile\n",
            Page::Applications => "A Select    Y Refresh    X Favorite    ZL Search    - Quit running app\nZR Manage profiles    L/R Tabs    B Disconnect\n",
            Page::HostSettings => "A Select    L/R Tabs    B Applications\nZR New profile    Y Edit    ZL Rename    X Delete profile\n",
        });
        if !self.notice.is_empty() {
            let _ = writeln!(text, "\n{}", self.notice);
        }
        text
    }
}
