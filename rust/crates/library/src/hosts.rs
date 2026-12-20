use artemis_host::App;
use artemis_settings::stable_host_profile_key;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::HashSet;

#[derive(Clone, Default, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HostEndpoint {
    pub label: String,
    pub address: String,
    pub priority: i32,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Clone, Default, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Favorite {
    pub id: i32,
    pub name: String,
    /// None means a C++ favorite with no UUID observation. Some("") means
    /// the authenticated application list explicitly had no UUID for this ID.
    #[serde(rename = "artemis_app_uuid", skip_serializing_if = "Option::is_none")]
    pub uuid: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Clone, Default, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Host {
    pub hostname: String,
    pub mac: String,
    pub address: String,
    #[serde(alias = "remoteAddress")]
    pub remote_address: String,
    pub endpoints: Vec<HostEndpoint>,
    pub favorites: Vec<Favorite>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

pub(crate) fn mac_key(mac: &str) -> Option<String> {
    let usable = stable_host_profile_key(mac, "", "");
    if usable.is_empty() {
        return None;
    }
    Some(
        usable
            .chars()
            .filter(char::is_ascii_hexdigit)
            .map(|ch| ch.to_ascii_lowercase())
            .collect(),
    )
}

pub(crate) const CREDENTIAL_ID: &str = "artemis_credential_id";

impl Favorite {
    /// Display and lookup key only. Launch must use the authenticated app list.
    pub fn selection(&self) -> App {
        App {
            id: self.id,
            name: self.name.clone(),
            uuid: self.uuid.clone().unwrap_or_default(),
            server_order: 0,
        }
    }
}

impl Host {
    pub fn connection_addresses(&self) -> Vec<&str> {
        let mut seen = HashSet::new();
        if self.endpoints.is_empty() {
            return [self.address.as_str(), self.remote_address.as_str()]
                .into_iter()
                .filter(|s| !s.is_empty() && seen.insert(*s))
                .collect();
        }
        let mut sorted = self.endpoints.iter().collect::<Vec<_>>();
        sorted.sort_by_key(|e| e.priority);
        sorted
            .into_iter()
            .map(|e| e.address.as_str())
            .filter(|s| !s.is_empty() && seen.insert(*s))
            .collect()
    }
    pub fn preferred_address(&self) -> &str {
        self.connection_addresses()
            .first()
            .copied()
            .unwrap_or_default()
    }
    pub fn profile_key<'a>(&'a self, server_mac: &'a str) -> &'a str {
        stable_host_profile_key(&self.mac, server_mac, self.preferred_address())
    }

    fn sync_addresses(&mut self) {
        let addresses = self.connection_addresses();
        let first = addresses.first().copied().unwrap_or_default().to_owned();
        self.remote_address = addresses.get(1).copied().unwrap_or_default().to_owned();
        self.address = first;
    }

    pub fn ensure_endpoints(&mut self) {
        self.endpoints.retain(|e| !e.address.is_empty());
        if self.endpoints.is_empty() {
            for (label, address, priority) in [
                ("Local", &self.address, 0),
                ("Remote", &self.remote_address, 1),
            ] {
                if !address.is_empty() && (priority == 0 || *address != self.address) {
                    self.endpoints.push(HostEndpoint {
                        label: label.into(),
                        address: address.clone(),
                        priority,
                        ..Default::default()
                    });
                }
            }
        }
        self.sync_addresses();
    }

    pub fn add_endpoint(&mut self, label: &str, address: &str) {
        if address.is_empty() {
            return;
        }
        self.ensure_endpoints();
        self.append_endpoint(HostEndpoint {
            label: label.into(),
            address: address.into(),
            ..Default::default()
        });
        self.sync_addresses();
    }
    fn append_endpoint(&mut self, mut incoming: HostEndpoint) {
        if let Some(old) = self
            .endpoints
            .iter_mut()
            .find(|e| e.address == incoming.address)
        {
            old.extra.extend(incoming.extra);
            return;
        }
        if incoming.label.is_empty() {
            incoming.label = "Custom".into();
        }
        incoming.priority = self
            .endpoints
            .iter()
            .map(|e| e.priority.saturating_add(1))
            .max()
            .unwrap_or(0)
            .max(0);
        self.endpoints.push(incoming);
    }
    pub fn is_favorite(&self, id: i32) -> bool {
        self.favorites.iter().any(|f| f.id == id)
    }
    // Existing preview directories use the digest of the original profile key.
    // Capture that path once when migrating trusted settings. New hosts derive
    // their directory from the user-entered address, never the HTTP server's MAC.
    fn digest(value: &[u8]) -> String {
        use sha2::{Digest, Sha256};
        use std::fmt::Write;
        let mut name = String::with_capacity(64);
        for byte in Sha256::digest(value) {
            write!(name, "{byte:02x}").unwrap();
        }
        name
    }

    fn saved_id(&self) -> Option<&str> {
        self.extra.get(CREDENTIAL_ID)?.as_str().filter(|id| {
            id.len() == 64 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        })
    }

    /// Safe path component for a host returned by HostLibrary. Keep this
    /// separate from the mutable profile lookup and certificate verification.
    pub fn credential_id(&self) -> String {
        self.saved_id().map(str::to_owned).unwrap_or_else(|| {
            Self::digest(format!("artemis-host-v1\0{}", self.preferred_address()).as_bytes())
        })
    }

    pub(crate) fn freeze_id(&mut self, loading: bool) -> bool {
        if self.extra.contains_key(CREDENTIAL_ID) {
            return self.saved_id().is_some();
        }
        let id = if loading {
            Self::digest(self.profile_key("").as_bytes())
        } else {
            self.credential_id()
        };
        self.extra.insert(CREDENTIAL_ID.into(), Value::String(id));
        true
    }

    pub(crate) fn shares_address(&self, other: &Host) -> bool {
        let others = other.connection_addresses();
        self.connection_addresses()
            .iter()
            .any(|a| others.contains(a))
    }

    pub fn matches(&self, other: &Host) -> bool {
        if let (Some(first), Some(second)) = (self.saved_id(), other.saved_id()) {
            return first == second && mac_key(&self.mac) == mac_key(&other.mac);
        }
        match (mac_key(&self.mac), mac_key(&other.mac)) {
            (Some(a), Some(b)) => a == b,
            _ => self.shares_address(other),
        }
    }

    pub(crate) fn merge(&mut self, mut source: Host) {
        if !source.hostname.is_empty() {
            self.hostname = source.hostname;
        }
        // Neither an address match nor a name is evidence of a new identity.
        // Preserve the original profile key, including the spelling of a MAC.
        source.extra.remove(CREDENTIAL_ID);

        self.extra.extend(source.extra);
        for endpoint in source.endpoints {
            self.append_endpoint(endpoint);
        }
        self.sync_addresses();
        for f in source.favorites {
            if let Some(old) = self.favorites.iter_mut().find(|old| old.id == f.id) {
                old.extra.extend(f.extra);
            } else {
                self.favorites.push(f);
            }
        }
    }

    pub(crate) fn set_favorite(&mut self, app: &App, on: bool) {
        let mut favorite = self
            .favorites
            .iter()
            .position(|f| f.id == app.id)
            .map(|n| self.favorites.remove(n))
            .unwrap_or_default();
        if on {
            favorite.id = app.id;
            favorite.name = app.name.clone();
            favorite.uuid = Some(app.uuid.clone());
            self.favorites.push(favorite);
        }
    }
}
