//! A read-only Applications snapshot while Wi-Fi or a VPN comes back.
//! Never keep the old authenticated transport, and never queue commands.
use super::*;
use artemis_display::{Action as Tap, Page};
use artemis_host_ui::keys::{DOWN, LEFT, RIGHT, UP, Y};
use std::time::{Duration, Instant};

struct Snapshot {
    browser: Browser,
    info: artemis_host::ServerInfo,
    apps: Vec<App>,
}

pub(super) struct Wake {
    index: usize,
    identity: String,
    #[cfg(feature = "switch-usb-probe")]
    pub(super) usb: bool,
    snapshot: Option<Snapshot>,
    pub(super) sampled: bool,
    attempts: usize,
    next: Option<Instant>,
}

impl Wake {
    #[cfg(any(test, target_os = "horizon"))]
    pub(super) fn new(index: usize, identity: String) -> Self {
        Self {
            index,
            identity,
            #[cfg(feature = "switch-usb-probe")]
            usb: false,
            snapshot: None,
            sampled: false,
            attempts: 0,
            next: Some(Instant::now()),
        }
    }

    fn failed(&mut self, now: Instant) {
        self.next = [2, 5, 10, 20]
            .get(self.attempts.saturating_sub(1))
            .map(|&seconds| now + Duration::from_secs(seconds));
    }

    fn current(&self, library: &Library) -> bool {
        library
            .hosts
            .list()
            .get(self.index)
            .is_some_and(|host| host.credential_id() == self.identity)
    }
}

impl Console {
    #[cfg(any(test, target_os = "horizon"))]
    pub(super) fn remember_wake_host(&mut self) {
        if let Some(wake) = &mut self.wake_host {
            wake.sampled = false;
            wake.attempts = 0;
            wake.next = Some(Instant::now());
            return;
        }
        let index = self.browser.host_index();
        let Some(saved) = self.library.hosts.list().get(index) else {
            return;
        };
        if !self
            .watched
            .as_ref()
            .is_some_and(|(i, t)| *i == index && t.same_host(&self.library, index))
        {
            return;
        }
        let Some(apps) = self.apps.take() else { return };
        self.browser.interrupt();
        let mut info = apps.host.info().clone();
        info.current_game = 0;
        info.current_game_uuid.clear();
        let mut wake = Wake::new(index, saved.credential_id());
        #[cfg(all(
            target_os = "horizon",
            feature = "switch-media",
            feature = "switch-usb-probe"
        ))]
        {
            wake.usb = apps.host.uses_usb();
        }
        wake.snapshot = Some(Snapshot {
            browser: std::mem::take(&mut self.browser),
            info,
            apps: apps.apps,
        });
        self.browser.saved(index);
        self.wake_host = Some(Box::new(wake));
    }

    pub(super) fn wake_page(&self) -> Option<Page> {
        let wake = self.wake_host.as_ref()?;
        let snapshot = wake.snapshot.as_ref()?;
        let mut model = model(&self.library, None, self.wol.as_ref());
        model.apps = Some(artemis_host_ui::Connected {
            info: &snapshot.info,
            apps: &snapshot.apps,
            identity: None,
            address: "",
        });
        let mut page = snapshot.browser.display(model, &self.message);
        page.theme = self.library.settings.global.theme;
        page.tab_focus = snapshot.browser.tab_focus();
        let profile = &self.library.settings.stream;
        page.footer_swaps = [profile.swap_ui_ab, profile.swap_ui_xy];
        if let Some(catalog) = self.catalog() {
            crate::localized::host(&catalog, &snapshot.browser, model, &mut page);
        }
        self.art
            .show_cached(&mut page, &wake.identity, snapshot.browser.grid_apps(model));
        Some(page)
    }

    pub(super) fn wake_input(&mut self, action: Tap, page: Option<&mut Page>) -> bool {
        let Some(wake) = &mut self.wake_host else {
            return false;
        };
        match action {
            Tap::Back | Tap::Buttons(B | PLUS) => {
                self.wake_host = None;
                self.art.clear();
                if let Some(pending) = &self.pending {
                    pending.cancel.cancel();
                }
                self.retire_check();
                self.watched = None;
                self.message.clear();
                return true;
            }
            Tap::Buttons(Y) if wake.next.is_none() => {
                wake.attempts = 0;
                wake.next = Some(Instant::now());
            }
            _ => {}
        }
        let Some(s) = &mut wake.snapshot else {
            return true;
        };
        let mut model = model(&self.library, None, self.wol.as_ref());
        model.apps = Some(artemis_host_ui::Connected {
            info: &s.info,
            apps: &s.apps,
            identity: None,
            address: "",
        });
        // Navigation only. Activation must come from a fresh input after
        // authentication, never from an event queued while offline.
        match action {
            Tap::Buttons(keys @ (LEFT | RIGHT | UP | DOWN)) => {
                if let Some(page) = page {
                    s.browser.controller(keys, model, page);
                } else {
                    s.browser.input(keys, model);
                }
            }
            Tap::Focus(_) | Tap::ScrollTabs(_) => {
                s.browser.touch(action, model);
            }
            _ => {}
        }
        true
    }

    pub(super) fn wake_failed(&mut self, now: Instant) {
        self.watched = None;
        if let Some(wake) = &mut self.wake_host {
            wake.failed(now);
            self.message = if wake.next.is_some() {
                "Host unavailable. Retrying...    B  Cancel"
            } else {
                "Host unavailable.    Y  Retry    B  Cancel"
            }
            .into();
        }
    }

    pub(super) fn reconnect_after_wake(&mut self, now: Instant) -> bool {
        let Some(wake) = &self.wake_host else {
            return false;
        };
        let index = wake.index;
        if self.browser.host_index() != index || !wake.current(&self.library) {
            self.wake_host = None;
            self.art.clear();
            self.message.clear();
            return true;
        }
        if !wake.sampled || wake.next.is_none_or(|when| now < when) {
            return false;
        }
        #[cfg(feature = "switch-usb-probe")]
        let usb_wait = wake.usb && {
            #[cfg(target_os = "horizon")]
            crate::usb::restart_after_wake();
            let live = crate::usb::active();
            !self.library.hosts.list()[index].endpoints.iter().any(|e| {
                e.address
                    .parse()
                    .is_ok_and(|a| crate::usb::resolve(&a, live).is_ok_and(|v| v.is_some()))
            })
        };
        #[cfg(not(feature = "switch-usb-probe"))]
        let usb_wait = false;
        let waiting = if usb_wait {
            Some("Waiting for Aria Link...    B  Cancel")
        } else if self.require_host_network(index).is_err() {
            Some("Waiting for Wi-Fi...    B  Cancel")
        } else if self.library.mesh.pending()
            && !self.library.target(index).is_ok_and(|t| t.has_lan())
        {
            Some("Waiting for VPN...    B  Cancel")
        } else {
            None
        };
        if let Some(text) = waiting {
            self.wake_host.as_mut().unwrap().sampled = false;
            if self.message == text {
                return false;
            }
            self.message = text.into();
            return true;
        }
        if self.check_worker_available().is_err() {
            return false;
        }
        self.wake_host.as_mut().unwrap().attempts += 1;
        if self.request_apps(index, Reload::Wake).is_err() {
            self.wake_failed(now);
        } else {
            let host = &self.library.hosts.list()[index];
            let name = if host.hostname.is_empty() {
                &host.address
            } else {
                &host.hostname
            };
            let label: String = name.chars().filter(|c| !c.is_control()).take(28).collect();
            self.message = format!("Connecting to {label}...    B  Cancel");
        }
        true
    }

    pub(super) fn finish_wake(&mut self, result: Result<Reply>) {
        let Some(wake) = &self.wake_host else { return };
        if let Ok(Reply::Apps(index, apps)) = result {
            if index == wake.index
                && wake.current(&self.library)
                && self.browser.host_index() == index
            {
                if let Some(s) = self.wake_host.take().and_then(|w| w.snapshot) {
                    self.browser = s.browser;
                } else {
                    self.browser.connected(index);
                }
                self.apps = Some(apps);
                self.message.clear();
                return;
            }
        }
        self.wake_failed(Instant::now());
    }
}
