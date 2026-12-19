//! Button-driven libnx front end. Blocking network work stays outside draw().
use crate::control::Result;
use crate::hosts::{self, Applications, Library};
use crate::pair::{generate_pin, Cancellation};
use artemis_library::Host;
use std::fmt::Write;
use std::thread::{Builder, JoinHandle};

pub const A: u64 = 1;
pub const B: u64 = 2;
pub const X: u64 = 4;
pub const Y: u64 = 8;
pub const R: u64 = 1 << 7;
pub const PLUS: u64 = 1 << 10;
const UP: u64 = 1 << 13;
const DOWN: u64 = 1 << 15;

#[derive(Clone, Copy, PartialEq)]
enum Page {
    Hosts,
    Profiles,
    Apps,
}

enum Reply {
    Found(Host),
    Paired,
    Apps(Box<Applications>),
}

struct Pending {
    task: JoinHandle<Result<Reply>>,
    cancel: Cancellation,
}

pub struct Console {
    library: Library,
    page: Page,
    host: usize,
    row: usize,
    apps: Option<Box<Applications>>,
    pending: Option<Pending>,
    message: String,
}

/// The libnx text console accepts single bytes. Host strings must not be
/// allowed to move the cursor or inject control sequences.
fn label(value: &str, width: usize) -> String {
    value
        .chars()
        .filter(|c| !c.is_control())
        .map(|c| if c.is_ascii() { c } else { '?' })
        .take(width)
        .collect()
}

impl Console {
    pub fn new(library: Library) -> Self {
        Self {
            library,
            page: Page::Hosts,
            host: 0,
            row: 0,
            apps: None,
            pending: None,
            message: String::new(),
        }
    }

    pub fn can_add(&self) -> bool {
        self.page == Page::Hosts && self.pending.is_none()
    }

    fn start(
        &mut self,
        message: String,
        work: impl FnOnce(Cancellation) -> Result<Reply> + Send + 'static,
    ) -> Result<()> {
        let cancel = Cancellation::default();
        let token = cancel.clone();
        let task = Builder::new()
            .stack_size(2 * 1024 * 1024)
            .spawn(move || work(token))?;
        self.pending = Some(Pending { task, cancel });
        self.message = message;
        Ok(())
    }

    pub fn add(&mut self, text: &str) -> Result<()> {
        if !self.can_add() {
            return Err("Already busy".into());
        }
        let address = text.parse()?;
        self.start("Checking host...    B  Cancel".into(), move |cancel| {
            Ok(Reply::Found(hosts::lookup_cancellable(address, &cancel)?))
        })
    }

    fn connect(&mut self, re_pair: bool) -> Result<()> {
        if cfg!(all(target_os = "horizon", not(feature = "switch-tls"))) {
            return Err("This build needs switch-tls for pairing and apps".into());
        }
        let target = self.library.target(self.host)?;
        if !re_pair && target.has_pin()? {
            self.start(
                "Loading applications...    B  Cancel".into(),
                move |cancel| {
                    Ok(Reply::Apps(Box::new(
                        target.applications_cancellable(&cancel)?,
                    )))
                },
            )
        } else {
            let pin = generate_pin()?;
            self.start(
                format!("Enter {pin} on the host.  B  Cancel"),
                move |cancel| {
                    target.pair(&pin, cancel)?;
                    Ok(Reply::Paired)
                },
            )
        }
    }

    pub fn error(&mut self, err: &str) {
        self.message = label(err, 70);
    }

    pub fn poll(&mut self) -> bool {
        if !self.pending.as_ref().is_some_and(|p| p.task.is_finished()) {
            return false;
        }
        let pending = self.pending.take().unwrap();
        self.message.clear();
        let result = pending
            .task
            .join()
            .unwrap_or_else(|_| Err("Network worker stopped".into()));
        if pending.cancel.cancelled() {
            return true;
        }
        if let Err(err) = result.and_then(|reply| self.apply(reply)) {
            self.error(&err.to_string());
        }
        true
    }

    fn apply(&mut self, reply: Reply) -> Result<()> {
        match reply {
            Reply::Paired => self.connect(false)?,
            Reply::Found(host) => {
                self.host = self.library.remember(host)?;
                self.message = "Saved host".into();
            }
            Reply::Apps(apps) => {
                self.apps = Some(apps);
                self.page = Page::Apps;
                self.row = 0;
            }
        }
        Ok(())
    }

    fn profiles(&self) -> Vec<&artemis_settings::Profile> {
        let key = self.library.hosts.list()[self.host].profile_key("");
        self.library.profiles.picker(key).collect()
    }

    fn move_row(&mut self, keys: u64) {
        let count = match self.page {
            Page::Hosts => self.library.hosts.list().len(),
            Page::Apps => self.apps.as_ref().map_or(0, |a| a.apps.len()),
            Page::Profiles => self.profiles().len() + 1,
        };
        if count == 0 {
            return;
        }
        let row = if self.page == Page::Hosts {
            &mut self.host
        } else {
            &mut self.row
        };
        *row = if keys & UP != 0 {
            (*row + count - 1) % count
        } else {
            (*row + 1) % count
        };
    }

    /// False exits the event loop. The caller owns platform keyboard entry.
    pub fn input(&mut self, keys: u64) -> Result<bool> {
        if keys == u64::MAX || keys & PLUS != 0 {
            return Ok(false);
        }
        if let Some(pending) = &self.pending {
            if keys & B != 0 && pending.cancel.cancel() {
                self.message = "Cancelling...".into();
            }
            return Ok(true);
        }
        self.message.clear();
        if keys & B != 0 {
            if self.page == Page::Hosts {
                return Ok(false);
            }
            if self.page == Page::Profiles && self.apps.is_some() {
                self.page = Page::Apps;
            } else {
                self.page = Page::Hosts;
                self.apps = None;
            }
            self.row = 0;
        } else if keys & (UP | DOWN) != 0 {
            self.move_row(keys);
        } else if !self.library.hosts.list().is_empty() {
            if keys & R != 0 && self.page != Page::Profiles {
                let key = self.library.hosts.list()[self.host].profile_key("");
                let active = self.library.profiles.selected_for_host(key);
                self.row = self
                    .profiles()
                    .iter()
                    .position(|p| Some(*p) == active)
                    .map_or(0, |i| i + 1);
                self.page = Page::Profiles;
            } else {
                match self.page {
                    Page::Hosts if keys & A != 0 => self.connect(false)?,
                    Page::Hosts if keys & Y != 0 => self.connect(true)?,
                    Page::Apps if keys & Y != 0 => self.connect(false)?,
                    Page::Apps if keys & X != 0 => {
                        if let Some(app) = self.apps.as_ref().and_then(|a| a.apps.get(self.row)) {
                            let on = !self.library.hosts.list()[self.host].is_favorite(app.id);
                            self.library.favorite(self.host, app, on)?;
                        }
                    }
                    Page::Profiles if keys & A != 0 => {
                        let id = self
                            .row
                            .checked_sub(1)
                            .map(|i| self.profiles()[i].id.clone());
                        self.library.select_profile(self.host, id.as_deref())?;
                        self.message = "Stream profile saved for this host".into();
                    }
                    _ => (),
                }
            }
        }
        Ok(true)
    }

    pub fn render(&self) -> String {
        let mut text = String::from("\x1b[2J\x1b[HArtemis Switch  |  Rust preview\n\n");
        let hosts = self.library.hosts.list();
        let selected = if self.page == Page::Hosts {
            self.host
        } else {
            self.row
        };
        let first = selected.saturating_sub(12);
        let mut item = |i: usize, name: &str| {
            let cursor = if i == selected { ">" } else { " " };
            let _ = writeln!(text, "{cursor} {}", label(name, 60));
        };
        match self.page {
            Page::Hosts => {
                for (i, h) in hosts.iter().enumerate().skip(first).take(13) {
                    item(i, &format!("{}  {}", h.hostname, h.preferred_address()));
                }
                if hosts.is_empty() {
                    text.push_str("No saved hosts. Press X to add a host.\n");
                }
                text.push_str("\nA  Apps    X  Add host    Y  Pair    R  Profile    +  Exit\n");
            }
            Page::Profiles => {
                let profiles = self.profiles();
                if first == 0 {
                    item(0, "Use global settings");
                }
                for (i, p) in profiles
                    .iter()
                    .enumerate()
                    .skip(first.saturating_sub(1))
                    .take(if first == 0 { 12 } else { 13 })
                {
                    item(i + 1, &p.name);
                }
                if let Some(p) = self.row.checked_sub(1).and_then(|i| profiles.get(i)) {
                    let (w, h) = p.dimensions(1280, 720);
                    let _ = writeln!(
                        text,
                        "\nHandheld  {w}x{h}    {} fps    {} kbps    {:?}",
                        p.fps, p.bitrate_kbps, p.video_codec
                    );
                    if h >= 1440 {
                        text.push_str("High resolutions may cause lag.\n");
                    }
                }
                text.push_str("\nA  Select profile    B  Back\n");
            }
            Page::Apps => {
                if let Some(apps) = &self.apps {
                    for (i, app) in apps.apps.iter().enumerate().skip(first).take(13) {
                        let star = if hosts[self.host].is_favorite(app.id) {
                            "* "
                        } else {
                            ""
                        };
                        item(i, &format!("{star}{}", app.name));
                    }
                }
                text.push_str("\nY  Refresh    X  Favorite    R  Stream profile    B  Back\n");
            }
        }
        let _ = writeln!(text, "\n{}", self.message);
        text
    }
}

impl Drop for Console {
    fn drop(&mut self) {
        if let Some(pending) = self.pending.take() {
            pending.cancel.cancel();
            // Do not allow libnx to close sockets while a worker still owns them.
            let _ = pending.task.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn host_profile_picker_and_network_errors() {
        let home = std::env::temp_dir().join(format!("artemis-ui-{}", std::process::id()));
        fs::create_dir(&home).unwrap();
        let mut ui = Console::new(Library::open(&home).unwrap());
        assert!(ui.can_add() && ui.render().contains("No saved hosts"));
        assert!(ui.add("https://pc").is_err());
        assert!(!ui.poll());
        ui.apply(Reply::Found(Host {
            hostname: "Room\x1b[2J".into(),
            address: "pc.local".into(),
            ..Default::default()
        }))
        .unwrap();
        assert!(!ui.render().contains("Room\x1b"));
        ui.input(R).unwrap();
        assert!(!ui.can_add());
        assert!(ui.render().contains("Use global settings"));
        ui.input(DOWN).unwrap();
        let name = ui.profiles()[0].name.clone();
        ui.input(A).unwrap();
        ui.input(B).unwrap();
        ui.input(R).unwrap();
        assert!(ui.render().contains(&format!("> {name}")));
        ui.input(B).unwrap();
        assert!(!ui.input(PLUS).unwrap());
        assert!(!ui.input(u64::MAX).unwrap());
        for file in fs::read_dir(&home).unwrap() {
            fs::remove_file(file.unwrap().path()).unwrap();
        }
        fs::remove_dir(home).unwrap();
    }
}
