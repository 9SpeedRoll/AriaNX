use crate::{storage, Profile, VideoCodec};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{collections::BTreeMap, fs, io, path::Path};

/// Keep the exact spelling of the saved MAC. Profile bindings are keyed by
/// the original string, even if serverinfo later changes separators or case.
pub fn stable_host_profile_key<'a>(
    stored_mac: &'a str,
    server_mac: &'a str,
    address: &'a str,
) -> &'a str {
    [stored_mac, server_mac]
        .into_iter()
        .find(|mac| {
            let mut digits = mac.bytes().filter(|b| !matches!(b, b':' | b'-' | b' '));
            digits.clone().count() == 12
                && digits.clone().all(|b| b.is_ascii_hexdigit())
                && digits.any(|b| b != b'0')
        })
        .unwrap_or(address)
}

pub const MAX_PROFILES: usize = 1024;

const PRESETS: &[(&str, i32, i32, i32)] = &[
    ("360p 30 0.5M", 360, 30, 500),
    ("360p 30 1M", 360, 30, 1000),
    ("480p 30 5M", 480, 30, 5000),
    ("480p 60 10M", 480, 60, 10000),
    ("540p 30 5M", 540, 30, 5000),
    ("540p 60 10M", 540, 60, 10000),
    ("720p 30 10M", 720, 30, 10000),
    ("720p 60 10M", 720, 60, 10000),
    ("720p 60 20M", 720, 60, 20000),
    ("720p 60 Low Latency", 720, 60, 10000),
    ("1080p 30 20M", 1080, 30, 20000),
    ("1080p 60 20M", 1080, 60, 20000),
    ("1080p 60 50M", 1080, 60, 50000),
    ("1080p 60 100M", 1080, 60, 100000),
    ("1440p 30 20M", 1440, 30, 20000),
    ("1440p 30 50M", 1440, 30, 50000),
    ("1440p 60 50M", 1440, 60, 50000),
    ("1440p 60 100M", 1440, 60, 100000),
];

#[derive(Deserialize)]
struct Document {
    profiles: Vec<Value>,
    #[serde(default)]
    host_profile: BTreeMap<String, String>,
    #[serde(default)]
    active_profile_id: String,
    /// Set once the network presets have been offered, so deleting them sticks.
    #[serde(default)]
    network_presets: bool,
}

/// In-memory edits must be explicitly saved. An empty saved library stays empty.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ProfileStore {
    profiles: Vec<Profile>,
    bindings: BTreeMap<String, String>,
    active: String,
    network_presets: bool,
}

impl ProfileStore {
    pub fn load(dir: impl AsRef<Path>) -> io::Result<Self> {
        let dir = dir.as_ref();
        let mut store = Self::default();
        if let Some(value) = storage::read(&dir.join("profile.json"))? {
            store.import(value, false)?;
        } else {
            if let Some(value) = storage::read(&dir.join("artemis_profiles.json"))? {
                store.import(value, false)?;
            } else {
                store.add_missing_defaults();
            }
            store.save(dir)?;
        }
        Ok(store)
    }

    pub fn save(&self, dir: impl AsRef<Path>) -> io::Result<()> {
        fs::create_dir_all(&dir)?;
        self.export_json(dir.as_ref().join("profile.json"))
    }

    pub fn export_json(&self, path: impl AsRef<Path>) -> io::Result<()> {
        if self.profiles.len() > MAX_PROFILES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "profile export exceeds 1024 entries",
            ));
        }
        let mut doc = json!({"schema_version":14,"profiles":self.profiles.iter().map(Profile::to_json).collect::<Vec<_>>(),"host_profile":self.bindings});
        if let Some(active) = self.active() {
            doc["active_profile_id"] = json!(active.id);
        }
        if self.network_presets {
            doc["network_presets"] = json!(true);
        }
        storage::write(path.as_ref(), &doc)
    }

    pub fn import_json(
        &mut self,
        path: impl AsRef<Path>,
        rename_on_conflict: bool,
    ) -> io::Result<usize> {
        let doc = storage::read(path.as_ref())?.ok_or(io::ErrorKind::NotFound)?;
        Ok(self.import(doc, rename_on_conflict)?)
    }

    /// Validate every record before mutating the library. As in schema 14,
    /// references to a conflicting ID continue to identify the original.
    pub fn import(&mut self, doc: Value, rename_on_conflict: bool) -> serde_json::Result<usize> {
        if doc
            .get("schema_version")
            .is_some_and(|v| !matches!(v.as_u64(), Some(0..=14)))
        {
            return Err(serde::de::Error::custom(
                "unsupported stream profile schema",
            ));
        }
        let doc: Document = serde_json::from_value(doc)?;
        // A compact array of empty objects can otherwise expand to millions
        // of fully populated profiles with freshly generated IDs.
        if doc.profiles.len().saturating_add(self.profiles.len()) > MAX_PROFILES {
            return Err(serde::de::Error::custom(
                "profile import exceeds 1024 entries",
            ));
        }
        let profiles = doc
            .profiles
            .into_iter()
            .map(|row| {
                let old_soup = row.get("soup").is_some_and(|v| v == true);
                let mut profile = Profile::from_json(row)?;
                if old_soup && matches!(profile.name.as_str(), "Soup" | "Soup (default)") {
                    // Preserve IDs and edits. Only undo the socket opt-in on an untouched preset.
                    let mut original = preset(&profile.name, 720, 60, 10000);
                    original.id.clone_from(&profile.id);
                    original.adaptive_socket_buffer = true;
                    if profile == original {
                        profile.name = "720p 60 10M (legacy)".into();
                        profile.adaptive_socket_buffer = false;
                    }
                }
                Ok::<_, serde_json::Error>(profile)
            })
            .collect::<Result<Vec<_>, _>>()?;
        self.network_presets |= doc.network_presets;
        let before = self.profiles.len();
        for mut profile in profiles {
            if self.get(&profile.id).is_some() {
                if !rename_on_conflict {
                    continue;
                }
                profile.name.push_str(" (import)");
                profile.id.clear();
            }
            if profile.id.is_empty() {
                profile.id = self.new_id();
            }
            self.profiles.push(profile);
        }
        for (host, id) in doc.host_profile {
            if self.get(&id).is_some() {
                self.select_for_host(&host, &id);
            }
        }
        if !self.set_active(&doc.active_profile_id) && self.active.is_empty() {
            if let Some(p) = self.profiles.first() {
                self.active = p.id.clone();
            }
        }
        Ok(self.profiles.len() - before)
    }

    fn new_id(&self) -> String {
        loop {
            let id = storage::id();
            if self.get(&id).is_none() {
                return id;
            }
        }
    }

    pub fn list(&self) -> &[Profile] {
        &self.profiles
    }
    pub fn get(&self, id: &str) -> Option<&Profile> {
        self.profiles.iter().find(|p| p.id == id)
    }
    pub fn active(&self) -> Option<&Profile> {
        self.get(&self.active).or_else(|| self.profiles.first())
    }
    pub fn set_active(&mut self, id: &str) -> bool {
        if self.get(id).is_none() {
            return false;
        }
        self.active = id.into();
        true
    }
    pub fn selected_for_host(&self, host: &str) -> Option<&Profile> {
        self.get(self.bindings.get(host)?)
    }
    /// An empty or unknown ID restores global settings for this host.
    pub fn select_for_host(&mut self, host: &str, id: &str) {
        if host.is_empty() {
            return;
        }
        if self.get(id).is_some() {
            self.bindings.insert(host.into(), id.into());
        } else {
            self.bindings.remove(host);
        }
    }
    pub fn picker(&self, host: &str) -> impl Iterator<Item = &Profile> {
        let current = self.bindings.get(host);
        self.profiles
            .iter()
            .filter(move |p| !p.hidden || current == Some(&p.id))
    }
    pub fn create(&mut self, name: &str, source: Option<&Profile>) -> String {
        let mut p = source.cloned().unwrap_or_default();
        p.apollo = Default::default();
        p.id = self.new_id();
        p.name = name.into();
        p.normalize();
        if self.active.is_empty() {
            self.active = p.id.clone();
        }
        let id = p.id.clone();
        self.profiles.push(p);
        id
    }
    pub fn update(&mut self, mut profile: Profile) -> bool {
        let Some(slot) = self.profiles.iter_mut().find(|p| p.id == profile.id) else {
            return false;
        };
        profile.apollo = Default::default();
        profile.normalize();
        *slot = profile;
        true
    }
    pub fn rename(&mut self, id: &str, name: &str) -> bool {
        if name.is_empty() {
            return false;
        }
        let Some(p) = self.profiles.iter_mut().find(|p| p.id == id) else {
            return false;
        };
        p.name = name.into();
        true
    }
    pub fn duplicate(&mut self, id: &str, name: &str) -> Option<String> {
        let p = self.get(id)?.clone();
        let name = if name.is_empty() {
            format!("{} copy", p.name)
        } else {
            name.into()
        };
        Some(self.create(&name, Some(&p)))
    }
    pub fn remove(&mut self, id: &str) -> bool {
        let Some(index) = self.profiles.iter().position(|p| p.id == id) else {
            return false;
        };
        self.profiles.remove(index);
        self.bindings.retain(|_, binding| binding != id);
        if self.active == id {
            self.active = self
                .profiles
                .first()
                .map(|p| p.id.clone())
                .unwrap_or_default();
        }
        true
    }
    /// Pre-alpha.10 entries have random IDs, and a user or import can
    /// reuse any preset name. Never overwrite or rebind an ambiguous entry.
    /// Supply a clean preset alongside it with an unambiguous label.
    pub fn restore_switch_presets(&mut self) {
        for &(name, height, fps, bitrate) in PRESETS {
            if self.profiles.len() >= MAX_PROFILES {
                break;
            }
            let mut template = preset(name, height, fps, bitrate);
            let default_name = format!("{name} (default)");
            if self.profiles.iter().any(|p| {
                if p.name != name && p.name != default_name {
                    return false;
                }
                template.id.clone_from(&p.id);
                template.name.clone_from(&p.name);
                p == &template
            }) {
                continue;
            }
            template.name = if self.profiles.iter().any(|p| p.name == name) {
                default_name
            } else {
                name.to_owned()
            };
            template.id = format!("switch-preset-{}", name.replace(' ', "-"));
            if self.get(&template.id).is_some() {
                template.id = self.new_id();
            }
            self.profiles.push(template);
        }
    }

    /// Give a library saved before the network presets existed its copy. The
    /// app calls this at startup, and the next save keeps the result.
    pub fn offer_network_presets(&mut self) {
        if !self.network_presets && !self.profiles.is_empty() {
            self.add_network_presets();
        }
    }

    /// Ready-made choices for the two networks a portable client meets most.
    /// They go first in the list and are ordinary profiles from then on.
    fn add_network_presets(&mut self) {
        self.network_presets = true;
        let mobile = Profile {
            video_codec: VideoCodec::H265,
            prevent_packet_loss: true,
            low_latency_pacing: false,
            balanced_pacing: false,
            frames_queue_size: 4,
            ..preset("Mobile data", 720, 30, 5000)
        };
        let wifi = Profile {
            video_codec: VideoCodec::H265,
            ..preset("5 GHz Wi-Fi", 1080, 60, 40000)
        };
        let mut at = 0;
        // Fixed IDs keep an unsaved preset the same from one load to the next.
        for (id, mut p) in [("network-mobile", mobile), ("network-wifi", wifi)] {
            if self.profiles.len() >= MAX_PROFILES || self.profiles.iter().any(|q| q.name == p.name)
            {
                continue;
            }
            if self.get(id).is_some() {
                continue;
            }
            p.id = id.into();
            self.profiles.insert(at, p);
            at += 1;
        }
    }

    pub fn add_missing_defaults(&mut self) -> usize {
        let count = self.profiles.len();
        self.add_network_presets();
        for &(name, resolution_height, fps, bitrate_kbps) in PRESETS {
            if self.profiles.iter().any(|p| p.name == name) {
                continue;
            }
            let mut p = preset(name, resolution_height, fps, bitrate_kbps);
            p.id = self.new_id();
            self.profiles.push(p);
        }
        if self.active.is_empty() {
            if let Some(p) = self.profiles.iter().find(|p| p.name == "720p 60 10M") {
                self.active = p.id.clone();
            }
        }
        self.profiles.len() - count
    }
}

fn preset(name: &str, resolution_height: i32, fps: i32, bitrate_kbps: i32) -> Profile {
    let low_latency = name == "720p 60 Low Latency";
    Profile {
        name: name.into(),
        resolution_height,
        fps,
        bitrate_kbps,
        low_latency_pacing: true,
        balanced_pacing: !low_latency,
        frames_queue_size: if low_latency { 2 } else { 3 },
        ..Profile::default()
    }
}

#[test]
fn switch_presets_restore_clean_values_without_overwriting_legacy_bindings() {
    let mut store = ProfileStore::default();
    store.add_missing_defaults();
    let id = store.profiles[2].id.clone();
    store.select_for_host("pc", &id);
    store.profiles[2].bitrate_kbps = 7777;
    store.restore_switch_presets();
    let mut loaded = ProfileStore::default();
    loaded
        .import(
            json!({"profiles":store.list().iter().map(Profile::to_json).collect::<Vec<_>>()}),
            false,
        )
        .unwrap();
    loaded.restore_switch_presets();
    assert_eq!(loaded.profiles.len(), PRESETS.len() + 3);
    store.restore_switch_presets();
    assert_eq!(store.profiles.len(), PRESETS.len() + 3);
    assert_eq!(store.profiles.last().unwrap().bitrate_kbps, PRESETS[0].3);
    assert_eq!(store.selected_for_host("pc").unwrap().bitrate_kbps, 7777);
}

#[test]
fn legacy_soup_preserves_host_binding_and_unmarked_names() {
    let mut old = preset("Soup", 720, 60, 10000);
    old.id = "old".into();
    old.adaptive_socket_buffer = true;
    let mut row = old.to_json();
    row["soup"] = json!(true);
    old.id = "mine".into();
    let mut store = ProfileStore::default();
    store
        .import(
            json!({"profiles":[row,old.to_json()],"host_profile":{"pc":"old"}}),
            false,
        )
        .unwrap();
    let migrated = store.selected_for_host("pc").unwrap();
    assert_eq!(migrated.id, "old");
    assert!(!migrated.adaptive_socket_buffer);
    assert_eq!(store.get("mine"), Some(&old));
}

#[test]
fn network_presets_are_offered_once_to_an_existing_library() {
    let dir = std::env::temp_dir().join(format!("artemis-presets-{}", std::process::id()));
    let load = |dir: &std::path::Path| {
        let mut store = ProfileStore::load(dir).unwrap();
        store.offer_network_presets();
        store
    };
    let mut old = ProfileStore::default();
    old.create("Mine", None);
    old.save(&dir).unwrap();
    let mut store = load(&dir);
    let names = |s: &ProfileStore| s.list().iter().map(|p| p.name.clone()).collect::<Vec<_>>();
    assert_eq!(names(&store), ["Mobile data", "5 GHz Wi-Fi", "Mine"]);
    assert_eq!(store.active().unwrap().name, "Mine");
    let id = store.list()[0].id.clone();
    store.remove(&id);
    store.save(&dir).unwrap();
    assert_eq!(names(&load(&dir)), ["5 GHz Wi-Fi", "Mine"]);
    fs::remove_dir_all(dir).unwrap();
}
