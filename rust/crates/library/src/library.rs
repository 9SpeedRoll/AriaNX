use crate::{
    hosts::{mac_key, CREDENTIAL_ID},
    Host,
};
use artemis_host::App;
use artemis_settings::Settings;
use serde::de::Error as _;

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct HostLibrary(Vec<Host>);

impl HostLibrary {
    /// Reload from a fresh list each time. Write back explicitly after edits
    /// or migration to persist the compacted list.
    pub fn from_settings(settings: &Settings) -> serde_json::Result<Self> {
        let mut library = Self::default();
        let mut ids = std::collections::HashSet::new();
        for item in &settings.hosts {
            let mut item = item.clone();
            if let Some(row) = item.as_object_mut() {
                if row.contains_key("remote_address") {
                    row.remove("remoteAddress");
                }
            }
            let mut host: Host = serde_json::from_value(item)?;
            host.ensure_endpoints();
            // Compact compatible legacy duplicates, preserving separately
            // bound rows and any address-only profile bindings.
            if !host.extra.contains_key(CREDENTIAL_ID) {
                if let Some(existing) = library
                    .0
                    .iter_mut()
                    .find(|h| h.profile_key("") == host.profile_key("") && h.matches(&host))
                {
                    existing.merge(host);
                    continue;
                }
            }
            if !host.freeze_id(true) || !ids.insert(host.credential_id()) {
                return Err(serde_json::Error::custom(
                    "Invalid or duplicate host credential ID",
                ));
            }
            library.0.push(host);
        }
        Ok(library)
    }
    pub fn write_to(&self, settings: &mut Settings) -> serde_json::Result<()> {
        settings.hosts = self
            .0
            .iter()
            .map(serde_json::to_value)
            .collect::<Result<Vec<_>, _>>()?;
        Ok(())
    }
    pub fn list(&self) -> &[Host] {
        &self.0
    }

    /// Change display order without re-merging addresses or assigning a new identity.
    pub fn move_host(&mut self, from: usize, to: usize) -> bool {
        if from >= self.0.len() || to >= self.0.len() || from == to {
            return false;
        }
        let host = self.0.remove(from);
        self.0.insert(to, host);
        true
    }

    /// An unauthenticated probe cannot choose a credential directory. Refuse
    /// conflicting or ambiguous identities to protect existing endpoints and pins.
    pub fn upsert(&mut self, mut host: Host) -> Option<usize> {
        host.extra.remove(CREDENTIAL_ID);
        host.ensure_endpoints();
        if host.preferred_address().is_empty() {
            return None;
        }
        let mac = mac_key(&host.mac);
        let mut matched = None;
        for (index, old) in self.0.iter().enumerate() {
            if mac.is_some() && old.shares_address(&host) && mac_key(&old.mac) != mac {
                return None;
            }
            if old.matches(&host) && matched.replace(index).is_some() {
                return None;
            }
        }
        if let Some(i) = matched {
            self.0[i].merge(host);
            return Some(i);
        }
        host.freeze_id(false);
        let id = host.credential_id();
        if self.0.iter().any(|old| old.credential_id() == id) {
            return None;
        }
        self.0.push(host);
        Some(self.0.len() - 1)
    }

    pub fn remove(&mut self, host: &Host) -> bool {
        let Some(i) = self.0.iter().position(|h| h.matches(host)) else {
            return false;
        };
        self.0.remove(i);
        true
    }
    pub fn set_favorite(&mut self, host: &Host, app: &App, on: bool) -> bool {
        let Some(h) = self.0.iter_mut().find(|h| h.matches(host)) else {
            return false;
        };
        h.set_favorite(app, on);
        true
    }
    pub fn has_any_favorite(&self) -> bool {
        self.0.iter().any(|h| !h.favorites.is_empty())
    }
}
