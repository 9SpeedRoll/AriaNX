use crate::Host;
use artemis_host::App;
use artemis_settings::Settings;

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct HostLibrary(Vec<Host>);

impl HostLibrary {
    /// Reload from a fresh list each time. Write back explicitly after edits
    /// or migration to persist the compacted list.
    pub fn from_settings(settings: &Settings) -> serde_json::Result<Self> {
        let mut library = Self::default();
        for item in &settings.hosts {
            let mut item = item.clone();
            if let Some(row) = item.as_object_mut() {
                if row.contains_key("remote_address") {
                    row.remove("remoteAddress");
                }
            }
            let host: Host = serde_json::from_value(item)?;
            library.insert(host, true);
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

    pub fn upsert(&mut self, host: Host) -> Option<usize> {
        self.insert(host, false)
    }
    fn insert(&mut self, mut host: Host, loading: bool) -> Option<usize> {
        host.ensure_endpoints();
        if let Some(i) = self.0.iter().position(|old| old.matches_for_upsert(&host)) {
            self.0[i].merge(host);
            return Some(i);
        }
        if !loading && host.preferred_address().is_empty() {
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
