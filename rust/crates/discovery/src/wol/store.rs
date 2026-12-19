use super::WakeOnLanOverride;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::Path;

/// Schema shared with the C++ client. Supply the stable host profile key
/// verbatim (paired MAC, otherwise server MAC, otherwise preferred address).
#[derive(Serialize, Deserialize)]
pub struct WakeOnLanOverridesStore {
    schema_version: u32,
    hosts: BTreeMap<String, WakeOnLanOverride>,
}

impl Default for WakeOnLanOverridesStore {
    fn default() -> Self {
        Self {
            schema_version: 1,
            hosts: BTreeMap::new(),
        }
    }
}

impl WakeOnLanOverridesStore {
    const FILE: &'static str = "artemis_wol_overrides.json";

    pub fn get(&self, key: &str) -> WakeOnLanOverride {
        self.hosts.get(key).cloned().unwrap_or_default()
    }

    pub fn set(&mut self, key: &str, settings: WakeOnLanOverride) {
        if !key.is_empty() {
            self.hosts.insert(key.to_owned(), settings);
        }
    }

    pub fn clear(&mut self, key: &str) {
        self.hosts.remove(key);
    }

    /// A missing store is normal. Reject corrupt or unknown versions so the
    /// caller won't accidentally overwrite settings with an empty map.
    pub fn load(directory: &Path) -> io::Result<Self> {
        let bytes = match fs::read(directory.join(Self::FILE)) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(e),
        };
        let store: Self = serde_json::from_slice(&bytes).map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidData, "Invalid Wake-on-LAN settings")
        })?;
        if store.schema_version != 1 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Unknown Wake-on-LAN schema",
            ));
        }
        Ok(store)
    }

    /// Explicitly persist pending changes with a same-directory rename.
    pub fn save(&self, directory: &Path) -> io::Result<()> {
        let destination = directory.join(Self::FILE);
        let temp = destination.with_extension(format!("json.{}.tmp", std::process::id()));
        let bytes = serde_json::to_vec_pretty(self)?;
        let mut options = OpenOptions::new();
        options.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&temp)?;
        let result = file.write_all(&bytes).and_then(|_| file.sync_all());
        drop(file);
        let result = result.and_then(|_| fs::rename(&temp, destination));
        if result.is_err() {
            let _ = fs::remove_file(temp);
        }
        result
    }
}
